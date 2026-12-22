# Use RattleRoute from HK

[HK](https://github.com/jdot-dev/hk) schedules tasks and reviews answers. RattleRoute enforces the listener's request limit across all clients. HK can also use local workers on its own. To use RattleRoute without HK, see [rr ask](operations.md#send-one-live-request).

## Preview offline

Use an HK build with `hk swarm init --gateway-model`. The following commands need no running gateway, keys, Basalt or OmniRoute. The placeholder model and port can be replaced with the listener's exact `RR_MODEL` and `RR_PORT`.

```sh
umask 077
work=$(mktemp -d)
hk swarm init "$work/plan" --project "$work" \
  --gateway-model "${RR_MODEL:-example/model-a:free}" \
  --gateway-port "${RR_PORT:-20138}" --requests 4
hk swarm run "$work/plan" --allow-cloud --check
```

Expect one shareable task, a route named `rr` and an unchecked provider. Read `tasks.jsonl` before running it. The example asks for a review of an unlimited retry policy. For a custom task with an exact-answer check, see [task.json](../examples/plan/task.json) and [pool.json](../examples/plan/pool.json).

Add `--with-basalt` during initialization to include a local worker. Only Basalt can receive private `--file` snapshots. A `--share-file` snapshot includes the file's path and contents and can go to the provider when you pass `--allow-cloud`. Without files the generated example contains synthetic text only.

## Run with a live gateway

[Start a listener](operations.md#serve-one-model) with the matching model and port. Give HK only `RR_CLIENT_KEY` for that listener. Keep the provider key in the gateway environment.

```sh
hk swarm run "$work/plan" --allow-cloud --check --probe
```

The probe can contact the provider catalog. If the route is ready and you intend to send the example to OpenRouter, run the following.

```sh
hk swarm run "$work/plan" --allow-cloud --out "$work/run"
hk swarm review "$work/run" --task example
```

The example checks only for eight bytes of output. Review the answer yourself. A valid zero-cost receipt can accompany an incorrect answer. If a request ends without a verified settlement, [check the ledger](operations.md#when-a-request-fails) before doing more work.

## How the two limits interact

HK's example allows four requests in a 24-hour project window. A separate `rr` ledger with four requests stays exhausted after its fourth dispatch, even when HK's window rolls over. The gateway advertises a small planning window over `GET /v1/models`. HK can reuse it with sequential `x-hk-ticket` values. Restarting `rr` changes its epoch, which invalidates old tickets. A ticket never skips the price check.

Add `--require-rattle` at initialization to require the gateway to report active Rattle checks. [hybrid.json](../examples/hybrid.json) adds local Basalt to the pool and sets `require_rattle` on the gateway. The remote route there offers `fix` and `long-context`. The sample `review` task would stay local. Enable the [native checker](../rattle/README.md) before relying on that route. HK checks a server-reported flag, so the local gateway still needs to be trusted.
