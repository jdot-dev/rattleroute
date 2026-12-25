# Terminal operator dashboard

```sh
rr routes tui /absolute/private/routes.json
rr routes tui /absolute/private/routes.json --live  # trusted running RR listener
rr routes tui /absolute/private/routes.json --once  # printable snapshot / script fallback
```

With both stdin and stdout attached to a terminal, the dashboard shows six numbered views. Type a command and press Enter: `1`–`6` selects a view, `n`/`p` (or `j`/`k`) pages, `/text` filters, `/` clears the filter, `r` refreshes, `?` toggles help, and `q` quits. EOF and Ctrl-C also exit. It uses ordinary terminal line input rather than raw keyboard mode. Outputs redirected to a file or pipe are plain text, show every view, and exit without waiting for input; `--once` explicitly chooses that mode.

- **Overview:** aliases eligible under the snapshot, configured targets, referenced accounts, pending debits, cooldowns and local remaining allowance.
- **Routes:** selected target, ordered candidates, access/strategy/attempt limit and blocking reasons.
- **Accounts:** provider/protocol, remaining account budgets, cooldown and pending attempt; aliases are grouped under the shared account (not counted as independent budgets).
- **Models:** configured requested and expected model IDs, eligibility, streaming/tools capability and size limits. This is the RR configured route view, not an upstream catalog probe.
- **Health / Review:** pending activity, cooldown and recorded outcomes/latency plus exact route-target blocking reasons. No health probe or repair action runs here.
- **Usage:** recorded completions and reported tokens, deduplicated across shared accounts. No provider billing or dollar claims; these are local counters and may be incomplete.

By default, the dashboard reads the same private manifest and disk snapshot as `rr routes status FILE`. The disk view cannot determine if a pending debit is active or orphaned: it reports `pending_unknown`, not `review`. Disk eligibility depends on the invoking process's credential environment and optional trailing `--allow-unpriced`; this preview does not enable cloud dispatch. With `--live`, RR uses the authenticated loopback `GET /v1/routes` status projection and verifies the state-path fingerprint; supply `RR_CLIENT_KEY` in the environment, never the command line, after verifying the listener. This view uses the running server's actual policy. No provider credential is loaded in live mode and `--allow-unpriced` is rejected there. A failed refresh shows status unavailable rather than a cached or disk-substitute result.

The terminal dashboard does not change configuration, acknowledge debts, probe upstream models, submit prompts or expose provider credentials. Route selection preview is not an availability guarantee: `rr routes explain FILE ID` offers detailed offline capability-based previews. For explicit, separate mutation and recovery commands see [Named routes](routing.md).

## Draft existing route ordering without applying it

The live editor uses the same authenticated route-config preview as the web
interface. It requires the operator-verified named listener and its existing
`RR_CLIENT_KEY` in the environment.

1. Start `rr routes tui FILE --live`, then type `d ALIAS` and press Enter.
2. The editor shows the running manifest revision, available strategies and
   exact configured target order. Change strategy with `s STRATEGY`, set a
   target priority with `p INDEX PRIORITY`, or move a target using
   `m FROM TO`. Indexes are one-based; priority is 0–65535.
3. `v` asks the real listener to validate the draft and render the before/after
   target order and default selection. `j` prints the exact draft JSON for
   copying into a private file. `q` discards the editor and returns to the
   dashboard. Nothing is written or activated by this editor.

The equivalent noninteractive workflow reads an absolute private draft file
(mode 0600, canonical parent 0700) and prints the validated result:

```sh
rr routes draft /absolute/private/routes.json /absolute/private/patch.json --live
rr routes draft /absolute/private/routes.json /absolute/private/patch.json --live --json
```

Use the route config projection to obtain the actual revision and target
identities. The patch contains only `revision` and `route` with the existing
alias `id`, an advertised `strategy`, and the complete ordered list of
existing `targets` (each has `account`, `model`, and `priority`). It cannot
change the identity set, account credentials, access policy, budgets, model
capabilities, attempt limits or endpoint addresses. The client validates
syntax and identity before sending the patch; the running planner validates
the change and supplies the selection. A revision mismatch or refusal fails
closed with no result. The live revision refers to the running configuration;
it may differ from the disk revision after manual edits. The terminal preview
is **not** an apply or staging command. Disk staging is a separate explicit
operator action using the independently validated config CLI; a successful
preview does not authorize it or reload the listener.

The combined backend smoke is `python3 -B tests/route_draft_pty.py /absolute/path/to/rr`
in a loopback-only namespace. It uses a synthetic manifest, real CLI + TUI
entrypoints, an inert local provider socket, and verifies auth/stale/invalid
draft handling and unchanged bytes. `cargo test --offline --locked --test
routes_draft_cli` tests the CLI against a strict synthetic contract fixture
including stale-race, mismatched-state and false-applied replies.

## OmniRoute terminal parity scope

The installed OmniRoute JS terminal interface has Overview, Combos, Providers, Keys, Logs, Health and Cost tabs, tab navigation, refresh and filtering. This RR slice implements equivalent operational views for named routes (combos), configured accounts/providers, model capabilities, allowance, review state and recorded usage using RR's own shared ledger. It deliberately does not suggest that local debits equal provider costs. Remaining parity includes full provider/model catalog discovery search, OAuth/key management and connection tests, activity/log explorer, monetary cost analytics, admin operations, explicit combo activation/strategy migration, background launch and richer raw-key or auto-refresh UI. OmniRoute-RS CLI also exposes doctor, MITM, OAuth, memory, skills and database import/export/backup; these are not implemented by the dashboard. No service is replaced by this terminal feature.
