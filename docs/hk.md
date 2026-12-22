# Use RattleRoute from HK

[HK](https://github.com/jdot-dev/hk) schedules tasks and reviews answers. RattleRoute enforces the listener's request limit across all clients. HK can also use local workers on its own. To use RattleRoute without HK, see [rr ask](operations.md#send-one-live-request).

## Preview offline

Use an HK build whose `hk swarm init --help` lists `--gateway-model` and `--share-goal`. The preview needs no gateway, keys, Basalt or OmniRoute. For a later live run, set `RR_MODEL` and `RR_PORT` to match the listener before creating the plan.

```sh
umask 077
work=$(mktemp -d)
printf '%s\n' 'Stop when used equals limit.' > "$work/rule.txt"
printf '%s\n' 'return used <= limit' > "$work/guard.py"
hk swarm init "$work/plan" --project "$work" \
  --gateway-model "${RR_MODEL:-example/model-a:free}" \
  --gateway-port "${RR_PORT:-20138}" --requests 4 \
  --share-goal 'Does this guard enforce the retry limit?' \
  --share-file rule.txt --share-file guard.py
hk swarm run "$work/plan" --allow-cloud --check
```

Expect one task, `review-001`, with two sources, an evidence check and an unchecked route named `rr`. Read `$work/plan/tasks.jsonl` before dispatch. HK snapshots the goal and files together during initialization. With `--allow-cloud`, the provider can receive the shared goal, relative paths and contents. Use `--separate` for unrelated files that need one review each.

For a private `--goal` or `--file`, add `--with-basalt` at initialization. A private input keeps the entire combined task local. Omit all goal and file flags to try the built-in synthetic retry example, whose task ID is `example`.

## Check a known answer instead

Use `--expect-file` with a goal when you already know the required output. HK stores the reference in the local plan and compares the answer after trimming surrounding whitespace. Keep the plan private. Neither the reference path nor its contents are included in the initial or correction prompt.

```sh
printf '%s\n' 'return used < limit' > "$work/expected.txt"
hk swarm init "$work/exact" --project "$work" \
  --gateway-model "${RR_MODEL:-example/model-a:free}" \
  --gateway-port "${RR_PORT:-20138}" --requests 4 \
  --share-goal 'Fix the comparison to enforce the rule. Return only the corrected line.' \
  --share-file rule.txt --share-file guard.py --expect-file expected.txt
hk swarm run "$work/exact" --allow-cloud --check --repair-once
```

This preview shows one initial request and at most one correction. Use `$work/exact` in place of `$work/plan` below to run this version. For a hand-written regular expression check, see [task.json](../examples/plan/task.json) and [pool.json](../examples/plan/pool.json).

## Run with a live gateway

[Start a listener](operations.md#serve-one-model) with the matching model and port. Give HK only `RR_CLIENT_KEY` for that listener. Keep the provider key in the gateway environment.

```sh
hk swarm run "$work/plan" --allow-cloud --check --probe
```

The probe can contact the provider catalog. If the route is ready and you intend to send the example to OpenRouter, run the following.

```sh
hk swarm run "$work/plan" --allow-cloud --out "$work/run"
hk swarm review "$work/run"
hk swarm review "$work/run" --task review-001 --with-brief
```

The summary flags findings and gaps. The task view includes the worker's answer and the frozen inputs. Omit `--with-brief` to leave out the snapshots. For `PASS` or `FAIL`, HK checks the required fields and matches cited quotes against the saved lines of every source. Here, `used == limit` still permits a retry. A supported `FAIL` can therefore have `accepted: true`. An `UNKNOWN` must name missing evidence. Check the conclusion yourself even when the citations match and the receipt reports zero cost.

Add `--repair-once` to the **run** command to allow one fresh attempt after a rejected review or an exact-answer mismatch. A valid finding or `UNKNOWN` goes to review without a rewrite. A correction through RattleRoute needs a fresh ticket and counts against both limits. If a dispatch lacks a verified settlement, [check the ledger](operations.md#when-a-request-fails) before proceeding.

## How the two limits interact

HK's example allows four requests in a 24-hour project window. A separate `rr` ledger with four requests stays exhausted after its fourth dispatch, even when HK's window rolls over. The gateway advertises a small planning window over `GET /v1/models`. HK can reuse it with sequential `x-hk-ticket` values. Restarting `rr` changes its epoch, which invalidates old tickets. A ticket never skips the price check.

Add `--require-rattle` at initialization to require the gateway to report active Rattle checks. [hybrid.json](../examples/hybrid.json) adds local Basalt to the pool and sets `require_rattle` on the gateway. The remote route there offers `fix` and `long-context`. The sample `review` task would stay local. Enable the [native checker](../rattle/README.md) before relying on that route. HK checks a server-reported flag, so the local gateway still needs to be trusted.
