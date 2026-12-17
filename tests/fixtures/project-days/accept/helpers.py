"""What every day's acceptance tests share: the CLI, a fresh name and an
amount drawn for this run, so a delivery that only knows the examples fails."""

import os
import random
import subprocess
import sys
import uuid

DRAW = random.SystemRandom()


def unique(prefix):
    """A name no other test uses."""
    return f"{prefix}-{uuid.uuid4().hex[:8]}"


def amount(low=100, high=99_999):
    """A fresh amount: its text (like "123.45") and its cents."""
    cents = DRAW.randint(low, high)
    return f"{cents // 100}.{cents % 100:02d}", cents


def thousands():
    """A fresh amount with a thousands separator (like "12,345.67")."""
    cents = DRAW.randint(100_000, 9_999_999)
    return f"{cents // 100:,}.{cents % 100:02d}", cents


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
