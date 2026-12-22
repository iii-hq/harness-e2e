#!/usr/bin/env python3
"""Download a suite's latest executions from Release Control for `harness-e2e insights`.

    RC_API_KEY=... python3 scripts/rc_executions.py regression out/rc
    harness-e2e insights out/rc

Writes `<out>/<suite>/<id>.test-execution.json` for each execution of the
suite that has runs (Release Control keeps the latest 20 per suite); a file
already there is kept. `insights` reads a test execution as the results
document it stores.
"""

import json
import os
import pathlib
import sys
import urllib.request

BASE = os.environ.get("RC_BASE_URL", "https://release.iii.dev/api")


def get(path):
    request = urllib.request.Request(
        f"{BASE}/{path}", headers={"Authorization": f"Bearer {os.environ['RC_API_KEY']}"}
    )
    with urllib.request.urlopen(request, timeout=120) as response:
        return json.load(response)


def main(suite, out):
    keys = [s["key"] for s in get("executions")["series"] if suite in (s.get("name"), s["key"])]
    if not keys:
        sys.exit(f"no suite {suite!r} in Release Control")
    target = pathlib.Path(out) / suite
    target.mkdir(parents=True, exist_ok=True)
    for execution in get(f"executions/series/{keys[0]}")["executions"]:
        if not execution.get("runCount"):
            continue
        path = target / f"{execution['id']}.test-execution.json"
        if not path.exists():
            path.write_text(json.dumps(get(f"test-executions/{execution['id']}")))
        print(path)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])
