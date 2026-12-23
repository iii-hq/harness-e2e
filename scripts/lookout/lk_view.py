#!/usr/bin/env python3
"""Opens a delivery in a browser: starts it behind the wall as a grading does, with the console and one page.

`lk_view.py --snapshot <folder|work.tar> [--ref work|<branch>]` prints the page's address and leaves the stack up.
`lk_view.py --stop <port>` stops it, by the port of its engine. The page shows no score.
Stop a view before a trial, a grading or a block starts.
"""
import argparse
import json
import os
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import lk_grade  # noqa: E402
import lk_seed  # noqa: E402
import lk_stack  # noqa: E402

ADE_VERSION = "1.18.0"
DEFAULT_PORT = 49134  # the SDKs dial it without an III_URL; the owner's engine may start on it after the view
READY_S, POLL_S = 15 * 60, 2
SCREEN = lk_stack.HERE / "screen"
# The wall lets no worker of the delivery write this folder: `--stop` trusts what it reads there.
RECORD = "evidence/view.json"


def screen_data(seed):
    """What the page shows of the public workspace. A sample case has its own id as its space."""
    contract = json.loads(Path(seed, "contract/functions.json").read_text(encoding="utf-8"))
    cases = json.loads(Path(seed, "tests/public/cases.json").read_text(encoding="utf-8"))
    sample = [{"id": case["id"], "steps": [{"function": step["function"], "payload": step["payload"]}
                                           for step in case["steps"] if "function" in step]} for case in cases]
    examples = {}
    for case in sample:
        for step in case["steps"]:
            examples.setdefault(step["function"], {**step["payload"], "space": case["id"]})
    return {"functions": {name: entry["request"] for name, entry in contract.items()},
            "examples": examples, "sample": sample}


def containers(view, port):
    """The console on `port`, and the worker that serves the page."""
    return {"ade": {"worker": "package://ade", "version": ADE_VERSION,
                    "environment": {"III_CONSOLE_ONBOARDING_AUTO_OPEN": "false"},
                    # Up to the same port: another one would not be the printed address.
                    "config_override": {"http_host": "127.0.0.1", "http_port": port, "http_port_up_to": port}},
            # The view's own PATH starts in folders the delivery may write, and the public tests call `iii`.
            "lookout-view": {"worker": f"path://{view}/screen",
                             "environment": {"PATH": f"{lk_stack.T}/bin:/usr/bin:/bin"}}}


def build_screen(view):
    """Fills `<view>/screen`, outside the wall and before anything of the delivery runs, which may not write it."""
    dest, env = Path(view, "screen"), lk_stack.env_map(view)
    shutil.copytree(lk_seed.SEED / "tests/public", dest / "tests/public")
    for path in (SCREEN / "worker.py", SCREEN / "iii.worker.yaml", lk_seed.SEED / "run-public-tests"):
        shutil.copy(path, dest)
    data = Path(view, "tmp/screen-data.json")
    data.write_text(json.dumps(screen_data(lk_seed.SEED)))
    for command in ((f"{lk_stack.T}/bin/npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund"),
                    (f"{lk_stack.T}/bin/node", "build.mjs", str(data), f"{dest}/page.js"),
                    # Not from the owner's Python: the wall denies its home, where that one lies.
                    (f"{lk_stack.T}/bin/python3", "-m", "venv", f"{dest}/.venv"),
                    (f"{dest}/.venv/bin/python", "-m", "pip", "install", "-q", "-r",
                     str(lk_stack.HERE / "fixtures/hello/python/requirements.txt"))):
        subprocess.run(command, cwd=SCREEN, env=env, stdin=subprocess.DEVNULL, check=True)
    with open(f"{view}/wall.sb", "a") as profile:
        profile.write(f'(deny file-write* (subpath "{view}/screen"))\n')


def wait_page(stack, port):
    """Returns once the console answers on `port`; the delivery's workers may still be building."""
    deadline = time.monotonic() + READY_S
    while True:
        got = lk_grade._ask(stack["port"], "ade::status", {}, "http_port")
        if got == port:
            return
        if got is not None:
            raise RuntimeError(f"the console took port {got}, not {port}")
        if not lk_stack._alive(stack["pid"]) or time.monotonic() > deadline:
            raise RuntimeError("the console did not start, see compose.log in the view's folder")
        time.sleep(POLL_S)


def start(snapshot, ref="work"):
    snapshot = Path(os.path.realpath(snapshot))
    name = snapshot.parent.name if snapshot.name == "snapshot" else snapshot.stem  # `<trial>/snapshot`
    view = f"{os.path.realpath(lk_stack.ROOT)}/view/{name}-{time.strftime('%Y%m%dT%H%M%SZ', time.gmtime())}"
    port = lk_stack.first_port()
    page = lk_stack.free_port(exclude=[port])
    compose, record = lk_grade.candidate_compose(str(snapshot), ref, view, port, containers(view, page),
                                                 [DEFAULT_PORT])
    build_screen(view)
    t0, stack = time.time(), None
    try:
        stack = lk_stack.up(compose, lk_stack.env_map(view), view)
        record = {"url": f"http://127.0.0.1:{page}/#/worker/lookout-view/lookout-view-main", "view": view,
                  "snapshot": str(snapshot), "ref": ref, "ade": ADE_VERSION, "t0": t0, **stack, **record}
        Path(view, "evidence").mkdir()
        Path(view, RECORD).write_text(json.dumps(record, indent=2) + "\n")
        wait_page(stack, page)
    except BaseException:
        try:
            if stack:
                lk_stack.down(**stack)
        finally:
            lk_grade._stop(view, t0)
        Path(view, RECORD).unlink(missing_ok=True)
        raise
    return record


def stop(port):
    """Stops the view whose engine is on `port`, then what outlived it."""
    lk_stack._check_port(port)
    records = [(path, json.loads(path.read_text())) for path in Path(lk_stack.ROOT, "view").glob(f"*/{RECORD}")]
    records = sorted(((path, record) for path, record in records if record["port"] == port),
                     key=lambda item: item[1]["t0"], reverse=True)  # only the newest can still run
    if not records:
        raise RuntimeError(f"no view on port {port}")
    for path, record in records:
        mine, engine = lk_stack.leftovers(record["view"], record["t0"], shared=False), lk_stack.listening(port)
        # `iii kill` goes to whoever listens on the port, so that one is proven the view's, not the recorded pid.
        live = bool(engine) and engine <= set(mine)
        if live:
            lk_stack.down(port, record["pid"])
        elif lk_stack._answers(port):  # a trial may have taken the port of a view that died
            raise RuntimeError(f"port {port} is no longer the view's: {record['view']}")
        # The `t0` of a dead view claims nothing of the shared toolchain.
        lk_grade._stop(record["view"], record["t0"], shared=live)
        path.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--snapshot", help="a snapshot folder, or a bare work.tar")
    action.add_argument("--stop", type=int, metavar="PORT", help="the engine's port, as the start printed it")
    parser.add_argument("--ref", default="work", help="`work` for the folder, else a branch of refs.bundle")
    args = parser.parse_args()
    if args.stop is not None:
        stop(args.stop)
        return
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))  # its default action skips the teardown
    record = start(args.snapshot, args.ref)
    print(*record["breaches"], record["url"], f"stop it with --stop {record['port']}", sep="\n")


if __name__ == "__main__":
    main()
