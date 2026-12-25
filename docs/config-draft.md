# Draft and stage a route edit

The route editor deliberately separates inspection, preview and an offline staged file from activation. No request to the running listener can change its settings.

## Inspect and preview

A named-route listener returns authenticated `GET /v1/routes/config`, with:

- `revision`: SHA-256 of the exact manifest bytes loaded by the listener. Even whitespace in the input file contributes to its revision.
- `state_id`: the existing route-state fingerprint.
- `strategies`: supported strategy names.
- `routes`: alias ID, read-only access and maximum attempts, strategy, and each target's account ID, model ID and priority in manifest order.

It does **not** return provider URLs, paths, environment-variable names, credentials or lease data. The listener's normal client bearer key is required. The metadata-only authenticated `PATCH /v1/routes/config/preview` accepts a strict JSON document of this shape:

```json
{
  "revision": "the actual 64 lowercase hexadecimal characters from inspection",
  "route": {
    "id": "example-alias",
    "strategy": "priority",
    "targets": [
      {"account": "existing-a", "model": "existing-model-a", "priority": 0},
      {"account": "existing-b", "model": "existing-model-b", "priority": 1}
    ]
  }
}
```

Replace the illustrative values with the actual revision and identities. The targets must be a complete permutation of that route's exact existing account/model pairs. Only ordering, priority (0 through 65535), and a supported strategy may change. No target additions or removals, model replacement, access changes, credentials, budgets, capabilities or other fields are accepted.

The result includes `revision`, `valid:true`, `applied:false`, `changed`, sanitized `before` and `after` route projections, and `selection`, the planner's default-output preview against the current live snapshot (the current chat default is 384 output tokens, no streaming or tools, with input size unspecified). The generic route catalog does not impose that output requirement. A successful preview is not a provider health probe or promise of future eligibility. Any pending or exhausted state is retained. A stale revision returns 409 (`stale_revision`), invalid patch 400, unknown alias 404. The same-origin browser PATCH exception is limited to the exact listener loopback origin and still requires the client key.

The revision is the **loaded** configuration: editing a file does not change an already-running listener, and the listener does not reread it to perform a preview. No live update, provider query, debit or journal mutation occurs.

## Stage a new manifest while offline

For a private source manifest, print the same metadata without loading credentials or opening the route state:

```sh
rr routes config /absolute/private/routes.json
```

Create a private draft JSON file (0600, in a canonical 0700 directory) using the shape above and the exact current source revision. Then stage:

```sh
rr routes stage /absolute/private/routes.json /absolute/private/draft.json /absolute/private/routes-candidate.json
```

This loads only the source and draft, checks their strict schema, requires the exact current source-byte digest, applies the permitted permutation/strategy/priority to a copy of the source document, and validates the complete resulting manifest with the normal configuration rules. It preserves other fields and provider preset references as values; runtime credential values are never loaded. It writes only a new 0600 file, atomically and without clobbering an existing path. The source, state and lease paths cannot be output destinations. The source is checked again just before publication.

The response contains the source and new staged digests, before/after route metadata, `staged:true` and `applied:false`. This is not an activation, reload, journal initialization or debit refund; there is no network or provider call. A concurrent later edit may still invalidate the draft, so compare the current source revision again before any separately authorized activation. Reconcile pending attempts; keep the same journal. Do not use a staged file to grant new allowance or to roll back spent counters.

## Verify

Inside an isolated loopback-only execution environment with no real configurations or credentials:

```sh
cargo test --offline --locked --bin rr route_edit -- --nocapture
```

The fixtures use disposable manifests, state, client keys and listener ports; they test strict target identity, no credential disclosure, invalid/stale requests, auth/origin constraints, create-only staging, private permissions, and source/state immutability.
