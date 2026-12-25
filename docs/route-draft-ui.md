# Route draft and preview (desktop + mobile)

The named-route dashboard at `/dashboard` and mobile app at `/app/` share one
editor. On the route inspection page select an existing route and choose
**Edit route draft**. The authenticated redacted configuration GET returns a
revision and the listener's supported strategies. You can change the strategy,
reorder existing targets, and edit 0–65535 integer priorities only. Access,
attempt limits, account membership, models, credentials and budgets remain
read-only. Editing is an in-memory draft.

**Validate & preview** sends the exact revision and full existing target
permutation to the named listener's metadata-only
`PATCH /v1/routes/config/preview`. The editor checks the returned revision,
before and after projections, `valid:true`, `applied:false`, and the actual
default-output planner candidate identities (current chat default 384 tokens; no stream/tools; input size unspecified). It then displays a validated
diff, selected target and candidate order. This is never a dispatch, save or
apply result. No actual apply button or endpoint is used. The revision is for
the loaded manifest, not an assertion that the disk file is unchanged behind
a running listener.

If validation rejects a draft, correct it. A 409 stale revision disables
further preview until you choose **Reload config · discard draft**. Older
listeners report that the editor/preview is unavailable; no success is assumed.
Switching routes or views, filtering, manual refresh, locking and page reload
discard drafts and abort pending previews. Auto-refresh pauses during a desktop
draft. The key remains in the existing page-memory session; no local/session
storage, cookies, URL credential, export or external request is added.

The separate [offline staging command](config-draft.md) implements create-only
staging with revision compare-and-swap. It does not activate a manifest.
Remaining administration parity: explicit operator installation/reload;
validated add/drop/rename routes;
account/provider credentials and OAuth onboarding; access/budget policy
administration; audited, paginated event history. None should be simulated
as successful writes by a client.

## Verification

The shared editor is exercised without browsers or GPU by:

```sh
nice -n 15 node --test web/shared/test_route_editor.cjs
```

When the stream operator and CPU conditions allow, use the combined built
binary and installed Playwright/Chromium in a loopback-only network namespace:

```sh
nice -n 15 python3 -B web/shared/test_editor_browser.py target/debug/rr
```

The browser harness checks desktop and 360px app with a disposable manifest,
actual combined preview endpoint and synthetic stale revision (altering only
the fixture request). It checks exact unchanged manifest/state bytes, zero
provider POST and debit, invalid input, revision reload, absent save/apply,
navigation lock and lack of credential persistence. Do not run this while
streaming/gaming or while the machine is under pressure.
