"""What every day's acceptance tests share: the CLI and a fresh name."""

import os
import subprocess
import sys
import uuid


def unique(prefix):
    """A name no other test uses."""
    return f"{prefix}-{uuid.uuid4().hex[:8]}"


def cli(*args):
    """Runs `python3 -m ledger` with the test's environment; returns stdout."""
    result = subprocess.run(
        [sys.executable, "-m", "ledger", *args],
        capture_output=True,
        text=True,
        timeout=60,
        env=dict(os.environ),
    )
    if result.returncode != 0:
        raise AssertionError(f"ledger {' '.join(args)} exited {result.returncode}: {result.stderr[-500:]}")
    return result.stdout.strip()
