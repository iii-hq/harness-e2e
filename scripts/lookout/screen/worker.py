"""Serves the page of a view to the console, and runs the public tests that stand beside this file."""
import os
import re
import subprocess
import sys
from pathlib import Path

from iii import register_worker

HERE = Path(__file__).resolve().parent


def ui_content(data):
    return {"content": (HERE / "page.js").read_text(encoding="utf-8"), "content_type": "text/javascript; charset=utf-8"}


def run_public_tests(data):
    p = subprocess.run([sys.executable, str(HERE / "run-public-tests")], stdin=subprocess.DEVNULL, capture_output=True,
                       text=True, errors="replace")
    lines = p.stdout.splitlines()
    count = re.fullmatch(r"(\d+)/(\d+)", lines[-1]) if lines else None
    if not count:
        raise RuntimeError(f"run-public-tests exited with {p.returncode}: {p.stderr[-2000:]}")
    return {"passed": int(count[1]), "total": int(count[2]),
            "failed": [line.rsplit(" ", 1)[0] for line in lines[:-1] if line.endswith(" fail")]}


iii = register_worker(os.environ["III_URL"])
iii.register_function("lookout-view::ui-content", ui_content)
iii.register_function("lookout-view::run-public-tests", run_public_tests)
iii.observe({"function_id": "ade::ui::asset", "args": {"kind": "script", "path": "lookout-view/page.js"}},
            "lookout-view::ui-content")
