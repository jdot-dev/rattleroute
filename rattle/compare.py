"""Check a Rattle policy against independent vectors, optionally adding HK and Rust."""

import argparse
import collections
import hashlib
import itertools
import os
import re
import struct
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
U32 = 2**32 - 1
U64 = 2**64 - 1
ANSWER = struct.Struct("<BIB")
NAMES = {
    "R": "reserve",
    "S": "step",
    "J": "replay",
    "Z": "explicit_zero",
    "I": "itemized",
    "B": "balanced",
    "L": "release",
    "P": "shareable",
    "C": "cloud_allowed",
    "A": "allocate",
    "H": "horizon",
    "O": "current",
    "T": "active",
    "G": "authorize",
    "E": "eligible_route",
    "F": "local_refusal",
    "Q": "quality_tier",
}


def check_sources(privacy):
    def functions(source, rattle=False):
        for part in source.read_text().split("\npub fn ")[1:]:
            decl, body = part.split("\n{" if rattle else " {", 1)
            signature = decl.split("\n    ensures ", 1)[0]
            yield signature, body.split("\n}", 1)[0]

    verified = sorted(functions(HERE / "src/lib.rt", True))
    if sorted(s.split("(")[0] for s, _ in verified) != sorted(NAMES.values()):
        raise SystemExit("Unexpected Rattle policy functions")

    rust = list(functions(HERE.parent / "src/policy.rs"))
    if privacy is None:
        hk = {NAMES[op] for op in "PCEFQ"}
        verified = [(s, body) for s, body in verified if s.split("(")[0] not in hk]
    else:
        rust.extend(functions(privacy))
    if sorted(rust) != verified:
        raise SystemExit("Policy signatures or bodies differ from checked Rattle source")
    print(f"Matched {len(rust)} Rust functions against Rattle source")


def frame(op, flags=(), event=0, numbers=(), text=b""):
    bits = sum(int(value) << pos for pos, value in enumerate(flags))
    buf = bytearray(64)
    struct.pack_into("4B", buf, 0, ord(op), bits, len(text), event)
    if text:
        if numbers or len(text) > 60:
            raise ValueError("invalid price frame")
        buf[4 : 4 + len(text)] = text
    else:
        struct.pack_into(f"<{len(numbers)}Q", buf, 8, *numbers)
    return buf


def bits(count):
    return itertools.product((False, True), repeat=count)


def detail_counts(n):
    return sorted({0, n, min(U64, n + 1)})


def vectors():
    # Each result is (permit/valid, remaining, pending), with unused fields zero.
    for n, tokens, flags in itertools.product(
        (0, 1, 2, 16, 256, U32), (0, 1, 2, 4095, 4096, 4097, U32), bits(3)
    ):
        send = n > 0 and 1 <= tokens <= 4096 and flags == (True, True, False)
        yield frame("R", flags, numbers=(n, tokens)), (send, n - send, False)

    for n, pending, event in itertools.product((0, 1, 2, 16, 256, U32), (False, True), range(256)):
        # The only two transitions are a debit from idle or a receipt from pending.
        table = {(True, ord("Z")): (True, n, False)}
        if n:
            table[False, ord("D")] = (True, n - 1, True)
        answer = table.get((pending, event), (False, n, pending))
        yield frame("S", (pending,), event, (n,)), answer

    # The longest potentially valid prefix consists of DZ pairs and at most one
    # trailing D. After the budget runs out only padding can follow.
    for size in range(8):
        for events in itertools.product(b"DZ.?", repeat=size):
            data = bytes(events)
            prefix = re.match(rb"(?:DZ)*D?", data).end()
            for limit in (0, 1, 2, 4):
                used = min(prefix, 2 * limit)
                valid = not data[used:].strip(b".")
                yield frame("J", event=limit, text=data), (valid, limit - (used + 1) // 2, used % 2)
    for used in range(61):
        data = (b"DZ" * 30)[:used].ljust(60, b".")
        yield frame("J", event=30, text=data), (True, 30 - (used + 1) // 2, used % 2)

    prices = set(b"0 00 +0 -0 0. 0.00 0.1 .0 0e0 1e-999 NaN Infinity null false".split())
    prices.update((b"", b" 0", b"0 ", b"0\n", b"0\x00", b"\\u0030", "０".encode()))
    for length in range(1, 59):
        prices.add(b"0." + b"0" * length)
        prices.add(b"0." + b"0" * (length - 1) + b"1")
    for seed in (b"0", b"0.0", b"0.000000"):
        for i, byte in itertools.product(range(len(seed)), range(256)):
            prices.add(seed[:i] + bytes([byte]) + seed[i + 1 :])
    for price in sorted(prices):
        zero = re.fullmatch(rb"0(?:\.0+)?", price) is not None
        yield frame("Z", text=price), (zero, 0, False)
        for flags in bits(4):
            release = zero and flags == (True, False, True, True)
            yield frame("L", flags, text=price), (release, 0, False)

    for flags in bits(3):
        valid = not flags[0] or all(flags[1:])
        yield frame("I", flags), (valid, 0, False)

    # Python arithmetic has unbounded precision. Include sums near both word limits.
    values = (0, 1, 2, 4095, 4096, 4097, U32, U32 + 1, U64 - 1, U64)
    for prompt, completion in itertools.product(values, repeat=2):
        total = prompt + completion

        for reported, limit, cached, reasoning in itertools.product(
            sorted({0, U64, (total - 1) & U64, total & U64, (total + 1) & U64}),
            (0, 1, 4095, 4096, 4097, U32),
            detail_counts(prompt),
            detail_counts(completion),
        ):
            valid = (
                0 < prompt
                and 0 < completion <= limit
                and total == reported
                and cached <= prompt
                and reasoning <= completion
            )
            yield (
                frame("B", numbers=(prompt, completion, reported, limit, cached, reasoning)),
                (valid, 0, False),
            )

    for flags in bits(2):
        yield frame("P", flags), (flags == (True, False), 0, False)
    for flags in bits(4):
        yield frame("C", flags), (flags == (True, True, False, False), 0, False)

    for flags in bits(5):
        cloud, allowed, healthy, fits, idle = flags
        ok = (not cloud or allowed) and all((healthy, fits, idle))
        yield frame("E", flags), (ok, 0, False)
    for flags in bits(4):
        yield frame("F", flags), (flags == (True, True, True, False), 0, False)

    # Every relevant pair for a physical ledger, plus the 32-bit boundaries.
    values = (*range(258), U32 - 1, U32)
    for x, y in itertools.product(values, repeat=2):
        fits = 1 <= y <= min(x, 256)
        yield frame("A", numbers=(x, y)), (fits, x - y if fits else x, False)
        n = min(x, y, 4)
        yield frame("H", numbers=(x, y)), (n != 0, n, False)
        for same in (False, True):
            yield frame("O", (same,), numbers=(x, y)), (same and x == y > 0, 0, False)
        # Use integer division with arbitrary precision for the thresholds.
        percent = 100 * x // y if y else 0
        tier = 1 if y < 4 or x > y else 2 if percent >= 75 else 0 if percent < 50 else 1
        yield frame("Q", numbers=(x, y)), (tier == 2, tier, False)

    times = (0, 1, 2, U32, U32 + 1, U64 - 1, U64)
    for now, end, same in itertools.product(times, times, (False, True)):
        yield frame("T", (same,), numbers=(now, end)), (same and now < end, 0, False)
    for left, limit, flags in itertools.product(
        (0, 1, 2, 16, 256, U32), (0, 1, 2, 4095, 4096, 4097, U32), bits(5)
    ):
        ok = flags == (True, True, False, True, True) and left > 0 and 1 <= limit <= 4096
        yield frame("G", flags, numbers=(left, limit)), (ok, left - ok, False)

    # All DAGs with four topologically numbered tasks. Derive ancestry separately
    # from the forward propagation used by HK. HK's own tests exercise its scheduler.
    edges = list(itertools.combinations(range(4), 2))
    for selected in bits(len(edges)):
        ancestors = [{node} for node in range(4)]
        for (parent, child), linked in zip(edges, selected):
            if linked:
                ancestors[child].update(ancestors[parent])
        for labels, tools in itertools.product(bits(4), repeat=2):
            private = {i for i in range(4) if not labels[i] or tools[i]}
            for node, opted_in in itertools.product(range(4), (False, True)):
                path_private = bool(ancestors[node] & private)
                flags = (opted_in, labels[node], tools[node], path_private)
                yield frame("C", flags), (opted_in and not path_private, 0, False)


def run(program, data, status=0):
    proc = subprocess.run(
        [program], check=False, input=data, capture_output=True, timeout=60, env={}
    )
    if proc.returncode != status or proc.stderr:
        raise SystemExit(
            f"{program.name} exited {proc.returncode} (expected {status}), "
            f"stderr length {len(proc.stderr)}"
        )
    return proc.stdout


def compare(programs):
    cases, expected = bytearray(), bytearray()
    counts, yes = collections.Counter(), collections.Counter()
    for data, result in vectors():
        name = NAMES[chr(data[0])]
        counts[name] += 1
        yes[name] += int(result[0])
        cases.extend(data)
        expected.extend(ANSWER.pack(*result))
    for name in NAMES.values():
        if not 0 < yes[name] < counts[name]:
            raise SystemExit(f"Missing positive or negative cases for {name}")
        print(f"{name} cases={counts[name]} accepted={yes[name]}")

    malformed = (
        b"\0",
        bytes(63),
        bytes(64),
        frame("Z")[:2] + b"\x3d" + bytes(61),
        frame("R", numbers=(U32 + 1, 1)),
        frame("R", numbers=(1, U64)),
        frame("S", numbers=(U64,)),
        *(frame(op, numbers=pair) for op in "AHOGQ" for pair in ((U64, 2), (2, U64))),
        frame("B", numbers=(1, 1, 2, U32 + 1)),
    )
    for program in programs:
        actual = run(program, cases)
        if len(actual) != len(expected):
            raise SystemExit(
                f"{program.name} output length {len(actual)}, expected {len(expected)}"
            )
        if actual != expected:
            first = next(i for i, (a, b) in enumerate(zip(actual, expected)) if a != b)
            idx = first // ANSWER.size
            offset = idx * ANSWER.size
            raise SystemExit(
                f"{program.name} mismatch at vector {idx} "
                f"{cases[idx * 64 : idx * 64 + 64].hex()} "
                f"{ANSWER.unpack_from(actual, offset)} != {ANSWER.unpack_from(expected, offset)}"
            )
        if run(program, b""):
            raise SystemExit(f"{program.name} produced output on EOF")
        for data in malformed:
            if run(program, data, 2):
                raise SystemExit(f"{program.name} answered a malformed request")
        print(
            f"{program.name} results_sha256={hashlib.sha256(actual).hexdigest()} "
            f"malformed_rejected={len(malformed)}"
        )
    print(
        f"decisions={sum(counts.values())} mismatches=0 input_sha256={hashlib.sha256(cases).hexdigest()}"
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("rattle", type=Path, help="Bazel-built shadow/policy_shadow")
    parser.add_argument(
        "privacy", nargs="?", type=Path, help="also compile Rust with HK's swarm/privacy.rs"
    )
    args = parser.parse_args()
    check_sources(args.privacy)
    program = args.rattle.resolve(strict=True)
    if args.privacy is None:
        compare((program,))
        return

    with tempfile.TemporaryDirectory(prefix="rr-compare-") as workdir:
        rust = Path(workdir) / "rust-policy"
        subprocess.run(
            ["rustc", "--edition=2021", "-Dwarnings", "-O", HERE / "shadow/rust.rs", "-o", rust],
            check=True,
            env={**os.environ, "HK_PRIVACY_SOURCE": str(args.privacy.resolve())},
        )
        compare((rust, program))


if __name__ == "__main__":
    main()
