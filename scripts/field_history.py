#!/usr/bin/env python3
"""What happened after each Harness release, for `harness-e2e insights --field`.

usage: field_history.py <iii-hq/workers checkout> <out.json> [--observed <telemetry.json>] [--catalog <bugs.json>]

Each release is a `harness/v*` tag of iii-hq/workers, with its date and the
next release. Its `bugs` are the real Harness bugs of config/lab/historical-
regressions.json whose fix first shipped in the next release: the release
certainly had them, and users met them after it shipped.

`--observed` adds what the product's telemetry saw of each release, as
exported from PostHog: {"<version>": {"sessions": n, "turns": n,
"failed_turns": n, "cost_usd": x}}. Without it, `observed` is null and the
bugs are the only reading of real use.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def key(version):
    return [int(part) for part in re.findall(r"\d+", version)]


def git(repo, *args):
    return subprocess.run(["git", "-C", repo, *args], capture_output=True, text=True, check=True).stdout


def main(argv):
    if len(argv) < 2:
        sys.exit(__doc__)
    repo, out = argv[0], Path(argv[1])
    observed = {}
    if "--observed" in argv:
        observed = json.loads(Path(argv[argv.index("--observed") + 1]).read_text())
    catalog_path = ROOT / "config/lab/historical-regressions.json"
    if "--catalog" in argv:
        catalog_path = Path(argv[argv.index("--catalog") + 1])
    catalog = json.loads(catalog_path.read_text())["entries"]
    tags = sorted(git(repo, "tag", "-l", "harness/v*").split(), key=key)
    versions = [t.removeprefix("harness/v") for t in tags]
    dates = dict(
        line.split(" ", 1)
        for line in git(repo, "for-each-ref", "--format=%(refname:short) %(creatordate:short)", "refs/tags/harness/").splitlines()
    )
    bugs = {}
    for bug in catalog:
        shipped = sorted(git(repo, "tag", "--contains", bug["fix"], "-l", "harness/v*").split(), key=key)
        if not shipped or tags.index(shipped[0]) == 0:
            continue
        affected = versions[tags.index(shipped[0]) - 1]
        bugs.setdefault(affected, []).append(
            {k: bug.get(k) for k in ("id", "bug_title", "critical", "category", "scenarios", "criteria", "fix", "pr", "date")}
        )
    releases = [
        {
            "version": version,
            "date": dates.get(f"harness/v{version}"),
            "next": versions[i + 1] if i + 1 < len(versions) else None,
            "bugs": bugs.get(version, []),
            "observed": observed.get(version),
        }
        for i, version in enumerate(versions)
    ]
    out.write_text(
        json.dumps(
            {
                "source": f"iii-hq/workers harness tags and {catalog_path.name}"
                + (" + product telemetry" if observed else ""),
                # Releases after the newest bug's fix have had no time to show theirs.
                "bugs_through": max((b["date"] for b in catalog), default=None),
                "releases": releases,
            },
            indent=1,
        )
        + "\n"
    )
    print(f"{len(releases)} releases, {sum(len(b) for b in bugs.values())} bugs on {len(bugs)} of them -> {out}")


if __name__ == "__main__":
    main(sys.argv[1:])
