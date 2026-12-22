# Use RattleRoute from HK

[HK](https://github.com/jdot-dev/hk) schedules tasks and reviews the answers. `rr` enforces the listener's independent request limit. Either can refuse work. To try the gateway without a scheduler, use [the standalone Python client](operations.md#send-one-live-request).

## Preview offline

Build HK and put its `hk` binary on your path. From the RattleRoute checkout, the following commands create a plan for a single synthetic code review. The task gives the model no tools. Its acceptance check expects exactly `return used < limit` apart from whitespace.

```sh
umask 077
work=$(mktemp -d)
python3 -IB - "$work" <<'PY'
import json, os, sys
from pathlib import Path

root = Path(sys.argv[1]).resolve()
plan = root / "plan"
plan.mkdir()
example = Path("examples/plan")
pool = json.loads((example / "pool.json").read_text())
task = json.loads((example / "task.json").read_text())
provider = pool["providers"][0]
if "RR_MODEL" in os.environ:
    provider["models"][0]["id"] = "openrouter/" + os.environ["RR_MODEL"]
port = int(os.environ.get("RR_PORT", "20138"))
provider["base_url"] = f"http://127.0.0.1:{port}/v1"
task["workdir"] = str(root)
(plan / "pool.json").write_text(json.dumps(pool, indent=2) + "\n")
(plan / "tasks.jsonl").write_text(json.dumps(task) + "\n")
PY
hk swarm run "$work/plan" --allow-cloud --check
```

Expect a shareable task with route `rr` and an unchecked provider. No key or server is needed for this preview. Inspect [the prompt](../examples/plan/task.json) and [the pool](../examples/plan/pool.json). The default model is a placeholder. To use a specific model, set `RR_MODEL` to its unprefixed ID and regenerate the plan.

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

Check the returned line and the run's acceptance result separately. A valid zero-cost receipt can accompany an incorrect answer. If a request ends without a verified settlement, [check the ledger](operations.md#when-a-request-fails) before doing more work.

## How the two limits interact

HK's example allows four requests in a 24-hour project window. A separate `rr` ledger with four requests stays exhausted after its fourth dispatch, even when HK's window rolls over. The gateway advertises a small planning window over `GET /v1/models`. HK can reuse it with sequential `x-hk-ticket` values. Restarting `rr` changes its epoch, which invalidates old tickets. A ticket never skips the price check.

[hybrid.json](../examples/hybrid.json) adds local Basalt to the pool and sets `require_rattle` on the gateway. The remote route there offers `fix` and `long-context`. The sample `review` task would stay local. Enable the [native checker](../rattle/README.md) before relying on that route. HK checks a server-reported flag, so the local gateway still needs to be trusted.
