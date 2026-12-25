# Operator parity integration — offline verified

**Review candidate, not a production deployment.** The complete isolated
verification passed on December 25, 2026. Live migration, provider account
onboarding, OAuth administration, actual billing, native app packaging and
advanced routing strategies remain separate work. The checked gateway and
account ledger safety boundaries stay in place.

## Verified result

- 92 Rust tests passed, zero failures or ignored (73 unit/HTTP, 6 ask CLI,
  4 ledger CLI, 1 cross-surface, 6 named-route CLI, 1 draft CLI, 1 terminal CLI).
  Includes all 14 previously ignored trusted HK/Rattle and client fixtures.
- Four mocked editor tests, locked offline build, strict all-target Clippy,
  formatting, and diff checks passed.
- Actual terminal/PTY draft preview, real desktop browser and mobile PWA
  operator views, both shared route editors, and previous RR1 reader fail-closed
  compatibility gate passed in a loopback-only network namespace.
- A draft preview uses the default chat output requirement (384 tokens at this
  revision), and rejects a lower-capacity target even if the generic route
  catalog lists it. Selection clients refuse inconsistent server envelopes.
- The predecessor compatibility fixture created a settled and a pending old
  debit with the previous verified binary, preserved the exact source and
  nonempty ledger during staging/preview, and consumed one new round-robin
  debit. The previous binary refused the cursor-bearing state, with the pending
  debit and counters preserved by the new reader.
- No production state, credentials, real provider requests, GPU inference or
  live configuration changes were used.

## Source scope

The operator surfaces share the authenticated named-route planner. Durable
round-robin advances only with a debit. Route editing permits only an exact
existing target permutation, priority and advertised strategy; the loaded
revision is checked. Explicit offline staging creates a new private file,
never activates or reloads a listener. The same-origin browser exceptions
are confined to metadata-only POST /v1/routes/explain and PATCH
/v1/routes/config/preview; browser inference remains forbidden.

The following runbook is for future reproduction. Run it from an isolated
review worktree, not a production deployment.

## Safe verification window

Ask the operator or verify from the stream/capture control state that broadcast,
recording and gaming are finished. An OBS process alone neither proves active
capture nor proves it is safe to compile. Do not stop it or other services.
Check CPU pressure/load and memory in two snapshots a short interval apart:

```sh
uptime
getconf _NPROCESSORS_ONLN
cat /proc/pressure/cpu
cat /proc/pressure/memory
free -h
ps -eo comm,pcpu,pmem,ni --sort=-pcpu | head -15
```

Wait for comfortably spare CPU (for example,
load below about half the available CPUs, low sustained CPU/memory pressure,
no memory thrashing) and sufficient available RAM. This is a conservative
operator gate, not a benchmark or fixed machine-wide rule. If stream/capture
state is unknown or load is still high, **defer**. Use `nice -n 15` for
everything, one Cargo build job (`-j1`), one test thread, sequential browser
runs, no GPU inference, and no external network. Stop and resume later if
interactive work begins or resource pressure rises; do not run competing
builds in the other worktrees.

## Reproducible verification (run only after the gate)

Supply the existing offline registry and locally verified, pinned test executables
from your own trusted environment. Do not publish local filesystem details.
If the offline cache is missing dependencies, report that blocker rather
than fetching from the network. This is a single disposable network/PID/IPC
namespace. It mounts only system binaries, the **candidate worktree**, the
offline registry, the two trusted HK checker fixtures, the verified wave-one
binary, and the existing local Python Playwright packages. Do not mount
operational manifests, journals, credential files, provider account values or
the real user browser profile. All requests are synthetic loopback fixtures.
The test browser's sandbox override stays confined to this namespace.

```bash
set -euo pipefail
candidate="$(pwd -P)"
registry="${RR_OFFLINE_REGISTRY:?set existing offline cargo registry path}"
hk="${RR_TRUSTED_HK_BINARY:?set verified HK binary path}"
policy="${RR_TRUSTED_POLICY_BINARY:?set verified policy binary path}"
legacy="${RR_VERIFIED_PREVIOUS_RR:?set verified previous rr binary path}"
playwright="${RR_LOCAL_PLAYWRIGHT_PACKAGES:?set installed Playwright package directory}"
hk_hash="${RR_TRUSTED_HK_SHA256:?set verified HK SHA256}"
policy_hash="${RR_TRUSTED_POLICY_SHA256:?set verified policy SHA256}"
legacy_hash="${RR_VERIFIED_PREVIOUS_SHA256:?set verified previous rr SHA256}"

test "$(git branch --show-current)" != main
test -n "$(git branch --show-current)"
test -z "$(git status --porcelain)"
git diff --check HEAD^ HEAD
test -d "$registry" && test -d "$playwright" && test -x "$legacy"
printf '%s  %s\n' "$hk_hash" "$hk" "$policy_hash" "$policy" "$legacy_hash" "$legacy" |
  sha256sum -c -

umask 077
mkdir -p target/wave2-verification
# Optional only when the verified target cache exists: reflink within the
# isolated worktree; don't share a writable target dir with the green branch.
if [ ! -d target/debug ] && [ -n "${RR_VERIFIED_TARGET_DIR:-}" ] && [ -d "$RR_VERIFIED_TARGET_DIR" ]; then
  nice -n 15 cp -a --reflink=always "$RR_VERIFIED_TARGET_DIR" target/debug
fi

nice -n 15 bwrap --unshare-net --unshare-pid --unshare-ipc --die-with-parent \
  --clearenv --ro-bind /usr /usr --symlink usr/bin /bin \
  --symlink usr/lib /lib --symlink usr/lib /lib64 \
  --proc /proc --dev /dev --tmpfs /tmp --dir /home/fixture \
  --setenv HOME /home/fixture --setenv PATH /usr/bin \
  --setenv CARGO_HOME /cargo --dir /cargo --ro-bind "$registry" /cargo/registry \
  --bind "$candidate" /work --chdir /work --dir /fixtures \
  --ro-bind "$hk" /fixtures/hk --ro-bind "$policy" /fixtures/policy \
  --ro-bind "$legacy" /fixtures/rr-verified-wave1 \
  --ro-bind "$playwright" /packages --setenv PYTHONPATH /packages \
  --setenv HK_TEST_BINARY /fixtures/hk --setenv HK_TEST_POLICY /fixtures/policy \
  --setenv HK_TEST_SHA256 "$policy_hash" \
  /usr/bin/bash -c '
    set -euo pipefail
    umask 077
    renice -n 15 -p "$$" >/dev/null
    test "$(ip -o link show | wc -l)" -eq 1
    ip -br link
    cargo fmt --all -- --check
    cargo test --offline --locked -j1 -- --include-ignored --test-threads=1
    cargo build --offline --locked -j1 --bin rr
    cargo clippy --offline --locked -j1 --all-targets -- -D warnings
    node --test web/shared/test_route_editor.cjs
    python3 -B tests/route_draft_pty.py /work/target/debug/rr
    python3 -B tests/legacy_rr1_compat.py /work/target/debug/rr /fixtures/rr-verified-wave1
    python3 -B web/dashboard/test_browser.py /work/target/debug/rr --require-explain
    node tests/app_browser.mjs /work/target/debug/rr /usr/bin/chromium
    python3 -B web/shared/test_editor_browser.py /work/target/debug/rr
  ' 2>&1 | tee "target/wave2-verification/$(date -u +%Y%m%dT%H%M%SZ)-gates.log"
git diff --check
git status -sb
```

The namespace starts only disposable fixtures. Three explicitly synthetic
provider POSTs in the predecessor compatibility gate (two old, one new) are
intentional, and the older web review fixture sends one to its local mock; the new editor tests
must send zero. No real provider inference is permitted. If any command fails,
leave the candidate labeled unverified, preserve the failure receipt, correct
the source in the candidate worktree, and retest affected gates plus the full
combined suite. Do not weaken assertions to make a build green.

## Acceptance criteria

1. All baseline tests and wave-two Rust tests pass including all 14 formerly
   ignored trusted HK/Rattle cases, with no unexpected ignored or failed
   tests. Count the actual results, not a predicted total. Strict all-target
   Clippy, formatting and diff checks pass.
2. Round-robin is advertised and operates as one durable cursor per alias and
   priority tier. Across restart, shared accounts retain limits; preview
   never advances rotation; blocked members and ambiguous attempts do not
   replay or refund a debit. Legacy checked HK1 format and guard stay intact.
3. Real combined config GET/PATCH validates exact revision and complete target
   identity permutation; rejects stale, unauthorized, invalid and cross-origin
   requests; no browser inference, write or reload. Offline staging creates
   only a new private file from CAS-validated source and preserves the original
   manifest, ledger, account fields, access, limits and untouched targets.
4. Actual CLI file preview and live terminal edit validate strategy, order,
   numeric priorities with before/after and selected target, stale/error
   handling and no writes. PTY exits normally without changing terminal
   mode or state. Desktop and mobile browser editors share real live output,
   validate round-robin, discard stale drafts, clear credentials, and never
   send a provider request. Wave-one browser and cross-surface tests still pass.
5. The separate legacy RR1 compatibility fixture initializes state with the
   verified wave-one binary, consumes a settled and an unresolved attempt using that old binary, proves
   both binaries read the nonempty RR1 without mutation, stages and previews a
   revision-bound round-robin route without clearing that debt, then consumes
   exactly one synthetic round-robin debit on the candidate, and
   proves old **status and serve** both fail closed against the resulting
   cursor-bearing RR1 file even with an old-supported balanced manifest. New
   reader retains that debit and cursor, no old-reader state mutation/replay.
   This is a format gate, not permission to test a rollback against real state.

**Deployment remains a separate decision after tests.** Existing journals
must not be reset or downgraded after a cursor is written; never restore an
old allowance or strip cursor fields to force an old binary to start. Confirm
actual provider onboarding and route migration/rollback separately; no
live traffic or production activation in this runbook.
