# Checking the policy with Rattle

The gateway runs in Rust. This directory holds a second implementation of its decision rules in [Rattle](https://github.com/anthropics/rattle/tree/3237c1496bb7566637d2bacf51c67d8c984d4e56), plus five rules shared with HK. You can compare the two offline or require the native checker to agree before `rr` dispatches a chat or releases an answer.

## What is covered

The [Rattle library](src/lib.rt) defines 17 functions. The gateway owns [12 Rust counterparts](../src/policy.rs). HK owns [the other five](https://github.com/jdot-dev/hk/blob/main/crates/hsk-cli/src/swarm/privacy.rs).

| Decisions | Property |
| --- | --- |
| `reserve`, `step`, `replay` | Debit only from an idle state with capacity. Settle only a pending debit. Reject gaps in the journal. |
| `explicit_zero`, `itemized` | Require plain decimal zero. A null upstream subtotal needs both zero components. |
| `balanced`, `release` | Check token counts, exact model, complete answer, zero cost and absence of BYOK. |
| `allocate`, `horizon` | Keep lane assignments within the pool. Bound a planning window by the ledger, current rate capacity and four attempts. |
| `current`, `active`, `authorize` | Check supplied ticket, lease and dispatch conditions together. |
| `shareable`, `cloud_allowed`, `eligible_route` | Apply privacy, consent and route availability before ranking. |
| `local_refusal`, `quality_tier` | Distinguish a pre-dispatch refusal from a lost answer. Require enough evidence before changing a route's quality tier. |

The [specifications](specs/Lib.antt) and [proofs](proofs/Invariants.antt) connect single decisions to histories. For a valid journal starting idle, the original budget equals settled requests plus any pending attempt plus remaining capacity. A fixed pool also accounts for unassigned capacity. A private ancestor on a dependency path blocks cloud eligibility.

These properties assume the inputs represent reality. The [parser](../src/wire.rs), [storage layer](../src/ledger.rs), scheduler, operating system, Rust compiler and provider billing are outside the proof. Source comparisons and finite test vectors help detect drift. They cannot prove that two compiled programs agree on every input.

## Build and compare offline decisions

Use x86-64 Linux, Bazel 9.3.1, Python 3 and stable Rust. Bootstrap [Rattle from source](https://github.com/anthropics/rattle/blob/3237c1496bb7566637d2bacf51c67d8c984d4e56/rattle/README.md#building-from-source) at `3237c1496bb7566637d2bacf51c67d8c984d4e56`. Read its [trust assumptions](https://github.com/anthropics/rattle/blob/3237c1496bb7566637d2bacf51c67d8c984d4e56/rattle/docs/THREAT_MODEL.md). Initial setup can fetch dependencies. Keep provider credentials out of the build environment.

Set `RATTLE_ROOT` to the absolute upstream directory containing `MODULE.bazel` and `build/rattle`. From the RattleRoute root, run the commands below. At the pinned revision `checked=off` selects the source build. Check the theorem, verdict and boundary tests explicitly.

```sh
set -eu
cargo test --locked --bin rr rust_and_rattle
cd rattle
test -x "$RATTLE_ROOT/build/rattle"
bazel build --override_module="rattle=$RATTLE_ROOT" --define checked=off \
  //:hk_reservation //shadow:policy_shadow
bazel test --override_module="rattle=$RATTLE_ROOT" --define checked=off \
  --test_output=all --cache_test_results=no //:boundary_test
program=bazel-bin/shadow/policy_shadow
test -s bazel-bin/hk_reservation.theorem
test -s "$program.theorem"
test ! -e "$program.verdict.axioms"
cmp "$program" "$program.verdict"
python3 -IB compare.py "$program"
```

Expect 14 [boundary tests](src/tests.rt) to pass. [compare.py](compare.py) matches 12 Rust functions against the Rattle source and checks the native Rattle program against an independent Python calculation. Look for `decisions=638263 mismatches=0`. Cases include invalid journals, usage boundaries, altered decimal spellings and privacy decisions. The program must also reject 18 malformed inputs.

To include HK, set `HK_ROOT` to a trusted checkout and run the next command from the same directory. This adds five source comparisons and compiles a Rust program that runs the same vectors alongside Rattle.

```sh
python3 -IB compare.py "$program" "$HK_ROOT/crates/hsk-cli/src/swarm/privacy.rs"
```

## Require the checker at runtime

Install the reviewed executable at a protected, canonical absolute path on x86-64 Linux with mode `0700`. Preserve the verified theorem and verdict files. Set `RR_RATTLE` to the executable and `RR_RATTLE_SHA256` to the lowercase SHA-256 from the trusted build record. Supply both to `rr serve` or `rr serve-pool`. Use the same pair with `rr status --json` to verify replay while stopped.

[The checker interface](../src/checker.rs) retains an open descriptor, checks the executable's bytes before each invocation and runs it via `/proc/self/fd` with an empty environment. Each 64-byte input carries flags, numbers, journal bytes or a decimal cost. The checker receives no prompt text, answer text, model IDs or keys. It runs with the operator's privileges. The runtime checks the pinned executable and its responses. It does not run the theorem prover.

Startup checks the protocol and the locked journals. Later checks cover the planning window, dispatch conditions, usage, release decision and journal transitions. A disagreement, malformed reply, failure or two-second timeout blocks the operation. After a debit, failure leaves the lane pending. A restart with checking disabled cannot clear a pending debit.

For the optional integration suite, return to the repository root. Set `HK_TEST_BINARY` to the absolute path of the built HK executable, `HK_TEST_POLICY` to the trusted native checker, and `HK_TEST_SHA256` to its reviewed digest. Include Python 3 on the path. The tests use local mock providers.

```sh
cargo test --workspace --locked -- --ignored --test-threads=1
```

## Challenge the proofs

[challenge.py](challenge.py) prepares 64 individual changes outside the checkout. Each one must fail at its expected proof obligation. An unrelated error or missing tool fails the check. The driver never executes a modified program.

For a fully offline build, [verify-isolated.sh](verify-isolated.sh) requires a merged `/usr` layout, Bash, coreutils, awk, Bubblewrap with unprivileged user namespaces, and the pinned upstream checkout with sibling `antt` and `x86-model` trees. Set `RATTLE_ROOT` as above. The driver defaults to `$RATTLE_ROOT/build/rattle` and `$RATTLE_ROOT/build/cargo/release/antt`. Override `RATTLE_BUILD` or `ANTT_BIN` if needed.

Use verified local inputs and a dedicated private output directory outside both checkouts. From this directory, run the original build before and after the challenges.

```sh
export BAZEL_BIN=/absolute/path/to/bazel-9.3.1-linux-x86_64
export BAZEL_REGISTRY=/absolute/path/to/local/registry
export BAZEL_DISTDIR=/absolute/path/to/archives
export BAZEL_CRATES=/absolute/path/to/crate/archives
export BAZEL_STATE="$(mktemp -d)"
results=$(mktemp -d)
./verify-isolated.sh
python3 -IB challenge.py --out "$results/trials" --runner ./verify-isolated.sh
python3 -IB challenge.py --verify "$results/trials"
./verify-isolated.sh
```

The positive build checks all 30 AnTT declarations, both theorem files, the program verdict and the boundary tests. Build outputs remain in `BAZEL_STATE`.
