#!/usr/bin/env python3
"""What the iii guide a vendor agent is pointed at says about building workers.

`lk_reach.py --out reach.json` starts an engine with iii-directory in a fresh trial folder.
"""
import argparse
import contextlib
import hashlib
import json
import os
import re
import signal
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import lk_stack  # noqa: E402

LANGUAGES = {"python": r"(?i)\bpython\b", "rust": r"(?i)\brust\b",
             # The verb "go" is not the language.
             "go": r"\bGo\b(?!-)|(?i:\bgolang\b)|```go\b"}
TEXTS = ("path://", "iii.worker.yaml", "pip install iii-sdk", "cargo add iii-sdk",
         "go get github.com/iii-hq/iii/sdk/packages/go/iii")


def names(text):
    return {**{k: bool(re.search(pattern, text)) for k, pattern in LANGUAGES.items()},
            **{k: k in text for k in TEXTS}}


@contextlib.contextmanager
def engine(trial, containers):
    """The port of a stack of these containers behind the trial's wall, stopped at the end.

    No agent runs in such a stack, so it may start beside the owner's own engines; a trial may not.
    """
    port, t0 = lk_stack.free_port(), time.time()
    if port != lk_stack.PORTS[0]:  # its toolchain processes would count as this stack's leftovers and be stopped
        raise RuntimeError(f"another Lookout stack runs: port {lk_stack.PORTS[0]} is in use")
    # Beside the trial's HOME, as a trial's stack: the secrets worker refuses a key file inside its project.
    compose = Path(trial, "stack/worker-compose.yaml")
    compose.parent.mkdir(exist_ok=True)
    compose.write_text(json.dumps({"engine": {"url": f"ws://127.0.0.1:{port}"}, "containers": containers}))
    stack = lk_stack.up(str(compose), lk_stack.env_map(trial), trial)
    try:
        yield port
    finally:
        try:
            lk_stack.down(**stack)
        finally:  # a worker that stays holds the trial's credential
            left = lk_stack.leftovers(trial, t0)
            for pid in left:
                with contextlib.suppress(ProcessLookupError):
                    os.kill(pid, signal.SIGTERM)
            if left:
                raise RuntimeError(f"processes outlived the stack: pid {', '.join(map(str, left))}")


def wait(port, function, payload, done):
    """The first answer `done` accepts, else the last one after 300 s: workers download at the first start."""
    deadline, answer, error = time.monotonic() + 300, None, None
    while time.monotonic() < deadline:
        try:
            answer = lk_stack.call(port, function, payload)
            if done(answer):
                return answer
        except (RuntimeError, subprocess.TimeoutExpired) as e:
            error = e
        time.sleep(2)
    if answer is None:
        raise RuntimeError(f"{function} did not answer in 300 s: {error}")
    return answer


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True)
    out = parser.parse_args().out
    trial = f"{lk_stack.ROOT}/reach-{time.strftime('%Y%m%dT%H%M%S')}"
    lk_stack.make_trial(trial)
    with engine(trial, {"iii-directory": {"worker": "package://iii-directory", "version": "latest"}}) as port:
        text = wait(port, "directory::skills::get", {"id": "iii"}, lambda skill: skill["body"])["body"]
    data = text.encode()
    Path(out).write_text(json.dumps({"bytes": len(data), "sha256": hashlib.sha256(data).hexdigest(),
                                     "names": names(text)}, indent=2) + "\n")


if __name__ == "__main__":
    main()
