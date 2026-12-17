#!/usr/bin/env python3
"""Builds the three archives of `library_rebuild` from the source task and the
pinned upstream tags, as the task's image builds its workspace.

    python3.11 build.py --task <LHTB>/tasks/commit0-multilib-tdd [--upstream DIR]

- workspace.tar.xz: what the session starts from. Each library's upstream
  checkout without its .git, .github, tests, pytest.ini, tox.ini and the PNG images of
  its docs; its package taken from the task's `solution/original` and stubbed
  by the task's `environment/stub_library.py`; this folder's `gate.py` and
  `progress.py`, the stubber's manifest, an empty `mytests/` and a
  `.gitignore` for the environment setup makes.
- hidden.tar.xz: the task's `tests/fixed_tests`, the files pytest runs.
- reference.tar.xz: the task's `solution/original` sources, for the control.

Without --upstream the tags are cloned into a temporary folder (network). Run
it with Python 3.11, the image's: the stubber writes with `ast.unparse`, whose
output follows the version. The same inputs give the same bytes.
"""

import argparse
import io
import json
import lzma
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
# name: (repository, tag, package folder in the checkout)
LIBS = {
    "tinydb": ("https://github.com/msiemens/tinydb", "v4.8.2", "tinydb"),
    "sortedcontainers": (
        "https://github.com/grantjenks/python-sortedcontainers",
        "v2.4.0",
        "sortedcontainers",
    ),
    "cachetools": ("https://github.com/tkem/cachetools", "v7.1.4", "src/cachetools"),
}
# What the image removes from the top of each checkout, and .github: its
# copilot notes describe the hidden suite.
DROPPED = {".git", ".github", "tests", "pytest.ini", "tox.ini"}
HIDDEN_HELPERS = {"__init__.py", "conftest.py", "context.py"}


def files_under(root: Path) -> dict:
    return {
        path.relative_to(root).as_posix(): path.read_bytes()
        for path in sorted(root.rglob("*"))
        if path.is_file() and not path.is_symlink()
    }


def kept(relative: str) -> bool:
    parts = relative.split("/")
    if parts[0] in DROPPED or "__pycache__" in parts or relative.endswith(".pyc"):
        return False
    # shortcut: the docs' PNG images (10 MB of benchmark plots) are left out.
    return not (parts[0] == "docs" and relative.endswith(".png"))


def stubbed(task: Path, scratch: Path) -> tuple:
    """Each library's stubbed package, and the stubber's manifest."""
    manifest = scratch / "allowed_nie.json"
    packages = {}
    for name in LIBS:
        package = scratch / "stubbed" / name
        package.mkdir(parents=True)
        for relative, data in files_under(task / "solution/original" / name).items():
            (package / relative).parent.mkdir(parents=True, exist_ok=True)
            (package / relative).write_bytes(data)
        subprocess.run(
            [
                sys.executable,
                str(task / "environment/stub_library.py"),
                str(package),
                "--label",
                name,
                "--manifest",
                str(manifest),
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        packages[name] = files_under(package)
    return packages, manifest.read_bytes()


def workspace(task: Path, upstream: Path, scratch: Path) -> dict:
    packages, manifest = stubbed(task, scratch)
    files = {
        ".gitignore": b"/.venv/\n",
        "allowed_nie.json": manifest,
        "gate.py": (HERE / "gate.py").read_bytes(),
        "progress.py": (HERE / "progress.py").read_bytes(),
        "mytests/__init__.py": b"",
    }
    for name, (_, _, package) in LIBS.items():
        for relative, data in files_under(upstream / name).items():
            if kept(relative) and not relative.startswith(package + "/"):
                files[f"libs/{name}/{relative}"] = data
        for relative, data in packages[name].items():
            files[f"libs/{name}/{package}/{relative}"] = data
    return files


def hidden(task: Path) -> dict:
    files = {}
    for name in LIBS:
        tests = task / "tests/fixed_tests" / name / "tests"
        for relative, data in files_under(tests).items():
            if "/" not in relative and (
                relative in HIDDEN_HELPERS
                or (relative.startswith("test_") and relative.endswith(".py"))
            ):
                files[f"{name}/tests/{relative}"] = data
    return files


def reference(task: Path) -> dict:
    return {
        f"{name}/{relative}": data
        for name in LIBS
        for relative, data in files_under(task / "solution/original" / name).items()
        if relative.endswith(".py")
    }


def pack(files: dict, out: Path) -> None:
    """A tar of `files` in path order, every entry owned by nobody at time 0."""
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w", format=tarfile.PAX_FORMAT) as tar:
        for name in sorted(files):
            info = tarfile.TarInfo(name)
            info.size, info.mode, info.mtime = len(files[name]), 0o644, 0
            tar.addfile(info, io.BytesIO(files[name]))
    out.write_bytes(lzma.compress(buffer.getvalue(), preset=9 | lzma.PRESET_EXTREME))
    print(f"{out.name}: {len(files)} files, {out.stat().st_size} bytes")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--task", type=Path, required=True)
    parser.add_argument("--upstream", type=Path, help="checkouts of the three tags, by name")
    args = parser.parse_args()
    if sys.version_info[:2] != (3, 11):
        sys.exit("build with Python 3.11: the stubbed sources follow the version")
    with tempfile.TemporaryDirectory() as scratch:
        scratch = Path(scratch)
        upstream = args.upstream
        if upstream is None:
            upstream = scratch / "upstream"
            for name, (repository, tag, _) in LIBS.items():
                subprocess.run(
                    ["git", "-c", "advice.detachedHead=false", "clone", "--quiet", "--depth", "1",
                     "--branch", tag,
                     repository, str(upstream / name)],
                    check=True,
                )
        pack(workspace(args.task, upstream, scratch), HERE / "workspace.tar.xz")
        pack(hidden(args.task), HERE / "hidden.tar.xz")
        pack(reference(args.task), HERE / "reference.tar.xz")
        for name in LIBS:
            (HERE / f"LICENSE.{name}").write_bytes((upstream / name / "LICENSE").read_bytes())
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
