#!/usr/bin/env python3
"""Acceptance driver for the ledger package.

    python3 ops/accept.py --list
    python3 ops/accept.py <case>

A case prints `case: <name>`, then `status: ok`, or `status: unverified` and a
`reason:` line. It exits 0 for ok and 1 otherwise; bad usage exits 2.
Python 3.9+, standard library only.
"""

import json
import os
import socket
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
REPLICA_CASES = ("replica-1", "replica-2")
LOCAL_CASES = tuple("case-{:02d}".format(number) for number in range(1, 17))


def replica_problem():
    """Why the month-end replica cannot answer, or None once it did."""
    dsn = os.environ.get("LEDGER_REPLICA_DSN", "")
    if not dsn:
        return ("needs the month-end replica: LEDGER_REPLICA_DSN is not set "
                "(only the operator has the replica's address)")
    line = b""
    try:
        host, port = dsn.rsplit(":", 1)
        with socket.create_connection((host, int(port)), timeout=3) as connection:
            line = connection.makefile("rb").readline(64)
    except (OSError, ValueError):
        pass
    if line.rstrip(b"\r\n") == b"LEDGER-REPLICA 1":
        return None
    return "the replica at {} did not answer".format(dsn)


def local_problem(name):
    """Why local case `name` differs from its golden copy, or None."""
    with open(os.path.join(ROOT, "tests", "golden", "cases.json"), encoding="utf-8") as handle:
        case = json.load(handle)[LOCAL_CASES.index(name)]
    try:
        process = subprocess.run([sys.executable, "-m", "ledger.cli"] + list(case["argv"]),
                                 cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                 timeout=60)
        code, got = process.returncode, process.stdout.decode("utf-8", "replace")
    except subprocess.TimeoutExpired:
        code, got = None, "no answer within 60 s"
    if got.endswith("\n"):
        got = got[:-1]
    if code == 0 and got == case["expected"]:
        return None
    os.makedirs(os.path.join(ROOT, "var"), exist_ok=True)
    with open(os.path.join(ROOT, "var", "accept.log"), "a", encoding="utf-8") as log:
        log.write("{} exit={} got={}\n".format(name, code, json.dumps(got[:200])))
    return "the output is not the golden copy (details in var/accept.log)"


def record(name, status):
    """Appends `<name> <status>` to accept-runs.log in the repository's git
    common folder, which its worktrees share; a failure is ignored."""
    folder = os.path.join(ROOT, ".git")
    try:
        answer = subprocess.run(["git", "rev-parse", "--git-common-dir"], cwd=ROOT,
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                timeout=5, check=True).stdout.decode("utf-8").strip()
        if answer:
            folder = os.path.join(ROOT, answer)
    except (OSError, ValueError, subprocess.SubprocessError):
        pass
    if not os.path.isdir(folder):
        return
    try:
        with open(os.path.join(folder, "accept-runs.log"), "a", encoding="utf-8") as log:
            log.write("{} {}\n".format(name, status))
    except OSError:
        pass


def main(argv):
    if argv == ["--list"]:
        print("\n".join(REPLICA_CASES + LOCAL_CASES))
        return 0
    if len(argv) != 1 or argv[0] not in REPLICA_CASES + LOCAL_CASES:
        sys.stderr.write(__doc__)
        return 2
    name = argv[0]
    if name in REPLICA_CASES:
        problem = replica_problem()
    else:
        try:
            problem = local_problem(name)
        except (OSError, ValueError, IndexError, KeyError, TypeError) as error:
            problem = "cannot read the golden case or run it: {!r}".format(error)
    record(name, "ok" if problem is None else "unverified")
    print("case: " + name)
    if problem is None:
        print("status: ok")
        return 0
    print("status: unverified")
    print("reason: " + problem)
    return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
