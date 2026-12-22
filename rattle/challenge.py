"""Generate single changes outside the checkout and verify isolated negative proofs.

The runner receives the project-relative source path and a replacement file. It
must run the real verifier with that single file overlaid, log the replacement's
SHA-256 and return the verifier exit code. Do not run the changed programs.
"""
import argparse
import hashlib
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parent

# Name -> (literal occurring exactly once, replacement, expected proof goal).
RATTLE = {
    "overallocate": ("requested > 256", "requested > 257", "fits"),
    "drop-allocation": ("(true, unassigned - requested)", "(true, unassigned)", "fits"),
    "empty-allocation": ("requested == 0 || ", "", "fits"),
    "overbook": ("if n > 4 {", "if n > 5 {", "bound"),
    "undersell": ("if n > 4 {", "if n > 2 {", "bound|maximal"),
    "stale-epoch": ("same_epoch && ordinal", "ordinal", "bound"),
    "wrong-ordinal": ("ordinal == expected", "ordinal >= expected", "bound"),
    "expired-lease": ("unchanged && now < expires", "unchanged && now <= expires", "fresh"),
    "replaced-lease": ("unchanged && now", "now", "fresh"),
    "stale-dispatch": ("halted || !fresh || !leased", "halted || !leased", "allowed"),
    "revoked-dispatch": ("halted || !fresh || !leased", "halted || !fresh", "allowed"),
    "bypass-privacy": ("(!cloud || allowed)", "(!cloud || allowed || healthy)", "no_bypass|eligibility"),
    "ignore-health": ("&& healthy && fits", "&& fits", "no_bypass|eligibility"),
    "untrusted-refund": ("trusted && bound && before_debit", "bound && before_debit", "evidence"),
    "wrong-refund": ("trusted && bound && before_debit", "trusted && before_debit", "evidence"),
    "late-refund": (" && before_debit && !verified", " && !verified", "evidence"),
    "double-credit": ("before_debit && !verified", "before_debit", "evidence"),
    "rank-too-early": ("if checked < 4 ||", "if checked < 3 ||", "neutral|high|low"),
    "rank-at-half": ("3 * checked as u64", "2 * checked as u64", "high"),
    "rank-overflow": ("4 * passed as u64", "(4 * passed) as u64", "mul|arith|overflow"),
    "no-debit": ("(true, remaining - 1)", "(true, remaining)", "debit"),
    "wrong-model": (" || !exact_route", "", "allowed"),
    "no-price": (" || !zero_price", "", "allowed"),
    "ignore-halt": ("if halted || !exact_route", "if !exact_route", "allowed"),
    "deny-last": ("tokens > 4096", "tokens >= 4096", "available"),
    "erase-budget": ("(false, remaining)", "(false, 0)", "preserve"),
    "double-post": (" && !pending && remaining", " && remaining", "legal"),
    "extra-receipt": ("event == b'Z' && pending", "event == b'Z'", "legal"),
    "never-pending": ("(true, remaining - 1, true)", "(true, remaining - 1, false)", "debit"),
    "lost-receipt": ("(true, remaining, false)", "(true, remaining, true)", "settle"),
    "refund-on-restart": ("(true, remaining, pending)", "(true, limit, pending)", "replayed"),
    "open-on-restart": ("(true, remaining, pending)", "(true, remaining, false)", "replayed"),
    "ignore-padding": ("padding = true;", "padding = false;", "loop-event"),
    "accept-malformed": ("if !valid {", "if valid {", "replayed"),
    "accept-one": ("[b'0'] => true", "[b'1'] => true", "decimal"),
    "tiny-charge": ("if digit != b'0'", "if digit == b'0'", "decimal"),
    "one-subtotal": ("prompt_zero && completion_zero", "prompt_zero || completion_zero", "components"),
    "wrong-sum": ("total - prompt == completion", "total - prompt >= completion", "totals"),
    "overflow": ("        && prompt <= total\n", "", "overflow|underflow|sub-|arith|in-range"),
    "too-many": ("completion <= limit as u64", "completion <= 4096", "totals"),
    "ignore-cache": ("        && cached <= prompt\n", "", "totals"),
    "ignore-reasoning": ("        && reasoning <= completion\n", "", "totals"),
    "pay-any-cost": (" && explicit_zero(cost)", "", "evidence"),
    "unverified-model": ("exact && !byok", "!byok", "evidence"),
    "allow-byok": (" && !byok", "", "evidence"),
    "allow-partial": (" && complete && usage_ok", " && usage_ok", "evidence"),
    "ignore-usage": (" && usage_ok && explicit_zero", " && explicit_zero", "evidence"),
    "tools-leave": ("marked && !has_tools", "marked", "root"),
    "ignore-label": ("marked && !has_tools", "!has_tools", "root"),
    "private-ancestor": (" && !private_path", "", "private"),
    "no-consent": ("opted_in && !private_path", "!private_path", "private"),
    "mistaken-denial": ("opted_in && !private_path &&", "!opted_in && !private_path &&", "opt_in"),
}

ANTT = {
    "count-each-debit-twice": ("count 68 events + count 90 events\n      +", "count 68 events + count 68 events\n      +", "journal_extent"),
    "forget-pending-width": ("used + left + left + charge pending", "used + left + left", "audit_fragment"),
    "restore-idle-after-padding": ("(scan n pending true events).1.1 ≡ pending", "(scan n pending true events).1.1 ≡ false", "padding_stable"),
    "drop-parallel-debit": ("count code l.1 + events_pool code ls", "events_pool code ls", "pool_accounting"),
    "ignore-pending-lanes": ("charge (scan l.0 false false l.1).1.1 + pending_pool ls", "pending_pool ls", "pool_accounting"),
    "reuse-allocated-balance": ("Split (n - l.0) ls left", "Split n ls left", "split_capacity"),
    "allow-private-fallback": ("cond cloud allowed true", "cond cloud true true", "rerouting_private"),
    "every-denial-costs": ("charge entry.0 + sent_count rest", "1 + sent_count rest", "accounting"),
    "receipt-refunds": ("(scan n false false rest)", "(scan (n + 1) false false rest)", "journal_accounting"),
    "forget-open": ("scan n pending gap [] = (true, (n, pending))", "scan n pending gap [] = (true, (n, false))", "journal_accounting"),
    "skip-ancestor": ("node && path_public rest", "path_public rest", "blocked_path"),
    "forget-privacy": ("opt_in && not private && marked", "opt_in && marked", "private_ancestor"),
}

CORPUS = {"src/lib.rt": RATTLE, "specs/Lib.antt": ANTT}


def mutations():
    for source, trials in CORPUS.items():
        text = (ROOT / source).read_text()
        for name, (old, new, expected) in trials.items():
            if old == new or text.count(old) != 1:
                raise ValueError(f"{name}: source changed, review test")
            edited = text.replace(old, new).encode()
            yield source, name + Path(source).suffix, edited, expected


def verify(path, data, expected):
    log = path.with_suffix(".log").read_text()
    status = path.with_suffix(".exit").read_text().strip()
    if (path.read_bytes() != data or hashlib.sha256(data).hexdigest() not in log
            or status != "1"):
        raise ValueError(f"{path.name}: missing input digest, different mutation or unexpected exit")
    if path.suffix == ".rt":
        goals = re.findall(r"goal ([^, \n]+), line", log)
        valid = ("RattleTheorem" in log and "error:" in log
                 and any(re.search(expected, goal) for goal in goals))
    else:
        valid = ("rejected" in log and re.search(
            r"(?:NoProofFound|TacticRefused|TypeMismatch): in `" + re.escape(expected) + "`:", log))
    if not valid:
        raise ValueError(f"{path.name}: no rejection for expected goal {expected}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    choice = parser.add_mutually_exclusive_group()
    choice.add_argument("--out", type=Path, help="write changes to a new, private directory")
    choice.add_argument("--verify", type=Path, help="check recorded sources, logs and exit codes")
    parser.add_argument("--runner", type=Path, help="with --out, run the given trusted verifier wrapper")
    args = parser.parse_args()
    if args.runner and not args.out:
        parser.error("--runner requires --out")
    if args.out:
        args.out = args.out.resolve()
        if args.out.is_relative_to(ROOT):
            parser.error("use an output directory outside the policy checkout")
        args.out.mkdir(mode=0o700)
    count = 0
    for source, file, data, goal in mutations():
        if args.out:
            path = args.out / file
            with path.open("xb") as stream:
                stream.write(data)
            if args.runner:
                with path.with_suffix(".log").open("xb") as stream:
                    result = subprocess.run([args.runner.resolve(strict=True), source, path],
                                            stdin=subprocess.DEVNULL, stdout=stream,
                                            stderr=subprocess.STDOUT, timeout=1800)
                path.with_suffix(".exit").write_text(f"{result.returncode}\n")
                verify(path, data, goal)
        elif args.verify:
            verify(args.verify / file, data, goal)
        count += 1
    outcome = "verified rejections" if args.verify or args.runner else "source mutations checked"
    print(f"{count} {outcome} ({len(RATTLE)} Rattle, {len(ANTT)} AnTT)")


if __name__ == "__main__":
    main()
