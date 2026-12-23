"""The seed workspace of one level, as a trial gets it."""
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import lk_private  # noqa: E402

SEED = HERE / "seed"
CASES = "tests/public/cases.json"
# What the registry served as `latest` on 2026-12-21. PRODUCT.md states them too.
PACKAGES = {"state": "0.24.1", "database": "0.6.9", "queue": "0.22.7", "cron": "0.23.1"}


def make(dest, level="L4", limit_min=None, rubric=None, index=None):
    """Fills the fresh folder `dest`; `rubric` and `index` are files, by default the private store's."""
    dest = Path(dest)
    if dest.exists() and any(dest.iterdir()):
        raise FileExistsError(f"{dest} is not empty")
    # lk_private.level takes its rubric from the environment alone.
    with mock.patch.dict(os.environ, {"LOOKOUT_RUBRIC": str(rubric)} if rubric else {}):
        cut = lk_private.level(level)
    shutil.copytree(SEED, dest, dirs_exist_ok=True, ignore=shutil.ignore_patterns("__pycache__", ".DS_Store"))
    task = (dest / "TASK.md").read_text()
    task = task.replace("@MINUTES@", str(limit_min or cut["limit_min"])).replace("@COUNT@", str(len(cut["functions"])))
    (dest / "TASK.md").write_text(task)
    if level != "L4":
        import lk_cases
        contract = json.loads(lk_private.CONTRACT.read_text())
        _write(dest / "contract/functions.json", {name: contract[name] for name in cut["functions"]})
        index = json.loads(Path(index or f"{lk_private.PRIVATE}/cases/public-index.json").read_text())
        cases = json.loads((SEED / CASES).read_text())
        _write(dest / CASES, lk_cases.public_slice(cases, index, cut["areas"]))
    tree = _tree_sha256(dest)
    _commit(dest)
    return {"tree_sha256": tree, "message_sha256": hashlib.sha256(task.encode()).hexdigest(), "level": level}


def _write(path, value):
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n")


def _tree_sha256(folder):
    """The sha256 over one `path\\0sha256(file)` line per file, sorted by path."""
    files = sorted(p.relative_to(folder).as_posix() for p in folder.rglob("*") if p.is_file())
    lines = [f"{name}\0{hashlib.sha256((folder / name).read_bytes()).hexdigest()}\n" for name in files]
    return hashlib.sha256("".join(lines).encode()).hexdigest()


def _commit(folder):
    # The owner's git settings (hooks, signing, ignored files, name) must not reach a trial.
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    # Git reads `git/ignore` and `git/attributes` there even without a global config.
    env.update(GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1", XDG_CONFIG_HOME="/dev/null")
    # No detached repack: the folder must be at rest when make returns, for whoever copies it next.
    who = ("-c", "user.name=Lookout", "-c", "user.email=lookout@example.invalid",
           "-c", "gc.auto=0", "-c", "maintenance.auto=false")
    for args in (("init", "-q", "-b", "main"), ("add", "-A"), (*who, "commit", "-q", "-m", "Start")):
        subprocess.run(["git", "-C", str(folder), *args], env=env, check=True)
