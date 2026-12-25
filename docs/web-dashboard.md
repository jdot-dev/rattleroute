# Local operator dashboard — first parity slice

Start a named-route listener with your existing private manifest and server-side
keys. Open `http://127.0.0.1:<manifest-port>/dashboard`. Use the listener's
`RR_CLIENT_KEY` in the password input; the dashboard clears the input and stores
the credential only in page memory. Refresh reads the local API. Lock clears the
key, data and pending requests. No provider requests or configuration writes
are made by the dashboard, and it does not expose an inference playground.
The listener's client key still grants access to enabled aliases outside the UI;
this is not a separately scoped operator credential.

The HTML/CSS/JS are compiled into the binary. No CDN, third-party JavaScript,
service worker, cookie, local/session storage, export, or extra web server is
needed. The static shell is public on the loopback listener; all data is read
through the existing bearer guard. No origin except the explicit 127.0.0.1
listener receives credentials. Strict content-security, no-store, frame denial
and no-referrer headers protect the static view.

## Workflow parity map

Reference: the installed OmniRoute v3.8.55 dashboard pages under
`src/app/(dashboard)/dashboard`, plus OmniRoute-RS
`web/src/components/Sidebar.tsx` and its actual page implementations. These
references inform navigation and workflows, not copied source or invented data.

| Reference workflow | RattleRoute web today | Remaining gap |
|---|---|---|
| Home / Overview (both) | Configured routes, eligible aliases, unique accounts, pending attempts, selected defaults; real live snapshot | Health probing, provider topology graph, caches/SDK quick-setup |
| Providers (both), Quota & Proxies (RS), Limits/Quota (JS) | Account inventory for referenced accounts, per-minute/day local request allowance, cooldown and latest outcome | Secure provider/account CRUD, OAuth/device-code enrollment, upstream quota sync, proxy configuration |
| Models Catalog (JS), Providers model inspector (RS) | Actual `/v1/models` eligible alias list and all configured target models/expected IDs/limits/capabilities | Provider catalog discovery/import and alias CRUD |
| Combos (JS), Combos & Routing (RS) | Ordered target cards and candidate eligibility with actual selected target; optional metadata-only `/v1/routes/explain` preview if present | Full builder with atomic manifest validation/save/reload, nested combos and broader strategies |
| Usage, Logs, Health, Costs (JS); Logs & Analytics (RS) | De-duplicated account counters, durable global ledger sequence, last outcome, in-flight vs review-required attempts | Bounded persisted per-attempt event journal, filterable history/time-window aggregates, verified price/billing evidence. No silent estimates. |
| API manager, OAuth, CLI setup, Playground, other reference pages | Not implemented in this read-only dashboard | Dedicated operator authorization, audited credential lifecycle, explicit approval before any provider dispatch |

The model catalog and routes status are separate snapshots. Local ledger
reservations do not establish provider charge or model processing. Missing
usage is not treated as billing evidence. Only routes currently referencing an
account are represented. The explain form sends requirements only, never a
prompt; older listeners without the endpoint report it as unavailable. If the
latest snapshot cannot be verified, the page locks and clears previous data
rather than showing stale state as live.

## Verification

`cargo test --offline --locked` includes loopback HTTP checks for static assets
and security headers, existing bearer protection, and zero provider dispatches
or debits during dashboard reads. The optional browser harness uses Python
Playwright and installed Chromium with disposable local state and a fake 503
provider. It exercises lock/auth, shared accounts, search, models, route
inspection, review after a synthetic pending debit, mobile layout, browser
storage and off-origin request prevention. Use a network-isolated environment.

```sh
python3 -B web/dashboard/test_browser.py target/debug/rr
# On the combined branch with the metadata-only explain endpoint:
python3 -B web/dashboard/test_browser.py target/debug/rr --require-explain
```
