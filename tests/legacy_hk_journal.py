#!/usr/bin/env python3
"""Check the old omniroute-hk and rr agree on disposable HK1 journals.

This is a stopped-listener compatibility check, not a service migration.
No credentials, actual ledger paths, listener or network are needed.
"""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile


MODEL = "example/compat:free"
LIMIT = 2


def run(binary, path, prefix, args, model=MODEL, limit=LIMIT):
    return subprocess.run(
        [str(binary), *args],
        env={
            f"{prefix}MODEL": model,
            f"{prefix}MAX_REQUESTS": str(limit),
            f"{prefix}LEDGER": str(path),
        },
        cwd=path.parent,
        capture_output=True,
        text=True,
        timeout=5,
        check=False,
    )


def binary_path(value):
    path = Path(value)
    if not path.is_absolute() or not path.is_file():
        raise argparse.ArgumentTypeError("supply an absolute path to an executable")
    return path


def main():
    if not __debug__:
        raise RuntimeError("run without Python assertion optimization")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy", required=True, type=binary_path)
    parser.add_argument("--rr", required=True, type=binary_path)
    args = parser.parse_args()

    binaries = (
        (args.legacy, "HK_GATEWAY_", ["--init-ledger"], ["--ledger-status"]),
        (args.rr, "RR_", ["init"], ["status", "--json"]),
    )
    header = f"HK1 {LIMIT} {MODEL}\n".encode()

    with tempfile.TemporaryDirectory(prefix="rr-hk-compat-") as folder:
        root = Path(folder).resolve()
        for i, (binary, prefix, init, _) in enumerate(binaries):
            created = root / f"created-{i}"
            result = run(binary, created, prefix, init)
            assert result.returncode == 0, (binary, result.stderr)
            assert created.read_bytes() == header + b"...."
            assert created.stat().st_mode & 0o777 == 0o600

        states = (
            ("fresh", b"....", 2, "ready", 0, False),
            ("partial", b"DZ..", 1, "ready", 1, False),
            ("spent", b"DZDZ", 0, "exhausted", 2, False),
            ("pending", b"D...", 1, "review", 0, True),
            ("pending-last", b"DZD.", 0, "review", 1, True),
        )
        for tag, events, remaining, state, settled, pending in states:
            path = root / tag
            fixture = header + events
            path.touch(mode=0o600, exist_ok=False)
            path.write_bytes(fixture)
            expected = dict(model=MODEL, limit=LIMIT, remaining=remaining, state=state)
            # Model/limit/remaining/state are shared. Older releases have only
            # a textual status command. rr additionally exposes the pending debit.
            for binary, prefix, _, status in (*binaries, binaries[0]):
                result = run(binary, path, prefix, status)
                assert result.returncode == 0, (tag, binary, result.stderr)
                if prefix == "HK_GATEWAY_":
                    legacy = dict(token.split("=", 1) for token in result.stdout.split())
                    assert {k: legacy[k] for k in expected} == {
                        k: str(v) for k, v in expected.items()
                    }, (tag, legacy)
                else:
                    report = json.loads(result.stdout)
                    fields = dict(
                        **expected,
                        debited=LIMIT - remaining,
                        settled=settled,
                        pending=pending,
                        pending_ordinal=LIMIT - remaining if pending else None,
                    )
                    assert {k: report[k] for k in fields} == fields, (tag, report)
                assert path.read_bytes() == fixture, (tag, "journal changed")

            # A switch or rollback must not reset old allowance. Both binaries
            # must refuse to initialize over the existing journal.
            for binary, prefix, init, status in binaries:
                assert run(binary, path, prefix, init).returncode != 0
                assert run(binary, path, prefix, status, limit=3).returncode != 0
                assert run(
                    binary, path, prefix, status, model="example/other:free"
                ).returncode != 0
                assert path.read_bytes() == fixture
            print(f"{tag}: remaining={remaining} state={state}")

        for tag, events in (("truncated", b"DZ"), ("malformed", b"ZD..")):
            path = root / tag
            path.touch(mode=0o600, exist_ok=False)
            fixture = header + events
            path.write_bytes(fixture)
            for binary, prefix, _, status in binaries:
                assert run(binary, path, prefix, status).returncode != 0
                assert path.read_bytes() == fixture
            print(f"{tag}: both refused")

    print("PASS: old -> rr -> old; no journal changed or allowance reset")


if __name__ == "__main__":
    main()
