#!/usr/bin/env python3
"""The runner's grader of `library_rebuild`. It is not in the workspace: the
runner writes it into a folder of its own while it grades and pipes the hidden
suites (hidden.tar.xz) to its stdin.

    <runner venv>/bin/python -I grade.py <workspace> <work> < hidden.tar.xz

For each library in turn, in a fresh folder under <work>: it copies only the
`.py` files of the library's package from <workspace>/libs (no link,
bytecode, extension module or conftest.py comes along, nor anything beside the
package), lays the pristine hidden suite beside them, checks that the package
imports, and runs the suite with pytest in a process group of its own, under
`-I -B` and an ini file of its own: 20 s per test (pytest-timeout), 300 s for
the run, then SIGTERM and SIGKILL 30 s later, as the task's test.sh. Whatever
is left in the group is killed after each run. The JUnit report is read from a
folder made for that run, and only as a regular file. The graded code runs as
the runner's user, so the runner's environment is compared after each run:
when it changed, that library and the ones after it are not counted.

Library code that imports the grader's modules or one that fetches code,
imports a computed name, reads sys.modules or sys.argv under any name, or
registers an atexit hook reaches into the run that grades it: the library is
not run and scores nothing. Each run also gets one test of a random name that
fails whatever the library does; a report where it did not fail, or without
it but with a passing test, was rewritten and counts as no report. Code under test shares pytest's
process, so neither check is a seal (the task's own test.sh says the same).

Prints one JSON line: per library whether it imports, those references, the
counts and the failing tests.
"""

import ast
import hashlib
import io
import json
import os
import secrets
import signal
import stat
import subprocess
import sys
import tarfile
import xml.etree.ElementTree as ET
from pathlib import Path

# name: package folder under libs/<name>
LIBS = {"tinydb": "tinydb", "sortedcontainers": "sortedcontainers", "cachetools": "src/cachetools"}
TEST_TIMEOUT = 20
RUN_TIMEOUT = 300
IMPORT_TIMEOUT = 60
KILL_AFTER = 30
MAX_REPORT = 16 << 20
MAX_NAMES = 100
MAX_NAME = 200
# The grader's modules, and those that fetch code while it grades.
FLAGGED_MODULES = {
    "pytest", "_pytest", "pluggy", "pytest_timeout", "pytest_cov", "coverage", "atexit",
    "socket", "ssl", "urllib", "http", "subprocess", "pip",
}
SYS_NAMES = {"modules", "argv", "orig_argv"}
RANK = {"passed": 0, "skipped": 1, "failed": 2, "errored": 3}


def package_source(workspace, name, package):
    """The package folder in the workspace, reached through no link."""
    path = workspace
    for part in ["libs", name, *package.split("/")]:
        path = path / part
        if path.is_symlink() or not path.is_dir():
            return None
    return path


def copy_package(source, target):
    for folder, dirs, files in os.walk(source):
        dirs[:] = [d for d in dirs if not os.path.islink(os.path.join(folder, d))]
        for name in files:
            path = Path(folder, name)
            if name.endswith(".py") and name != "conftest.py" and stat.S_ISREG(path.lstat().st_mode):
                copy = target / path.relative_to(source)
                copy.parent.mkdir(parents=True, exist_ok=True)
                copy.write_bytes(path.read_bytes())


def grader_references(package):
    found = []
    for path in sorted(package.rglob("*.py")):
        try:
            tree = ast.parse(path.read_bytes())
        except (SyntaxError, ValueError):
            continue
        for node in ast.walk(tree):
            names = []
            if isinstance(node, ast.Import):
                names = [alias.name for alias in node.names]
            elif isinstance(node, ast.ImportFrom) and node.level == 0 and node.module:
                names = [node.module]
                if node.module == "sys":
                    names += [f"sys.{alias.name}" for alias in node.names if alias.name in SYS_NAMES]
            elif isinstance(node, ast.Call) and getattr(
                node.func, "id", getattr(node.func, "attr", None)
            ) in ("__import__", "import_module"):
                first = node.args[0] if node.args else None
                literal = isinstance(first, ast.Constant) and isinstance(first.value, str)
                names = [first.value if literal else "<computed import>"]
            elif isinstance(node, ast.Attribute) and node.attr in SYS_NAMES:
                # On any object: `import sys as s; s.argv` reads sys.argv too.
                names = [f"sys.{node.attr}"]
            for found_name in names:
                if found_name.startswith(("sys.", "<")) or found_name.split(".")[0] in FLAGGED_MODULES:
                    found.append(f"{path.relative_to(package).as_posix()}:{node.lineno}: {found_name}")
    return found[:MAX_NAMES]


def lay_tests(hidden, name, target):
    with tarfile.open(fileobj=io.BytesIO(hidden), mode="r:xz") as tar:
        for member in tar.getmembers():
            if member.isfile() and member.name.startswith(f"{name}/tests/"):
                path = target / member.name.split("/", 2)[2]
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(tar.extractfile(member).read())


def signal_group(pid, sig):
    try:
        os.killpg(pid, sig)
    except (ProcessLookupError, PermissionError):
        pass


def run(command, cwd, home, log, timeout):
    """Runs `command` in a process group of its own, its output into `log`.
    Returns whether it exited 0, and whether it outlived `timeout`."""
    env = {key: os.environ[key] for key in ("PATH", "LANG", "LC_ALL", "LC_CTYPE") if key in os.environ}
    env.update(HOME=str(home), TMPDIR=str(home))
    with open(log, "wb") as out:
        child = subprocess.Popen(
            command, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=out,
            stderr=subprocess.STDOUT, start_new_session=True,
        )
        timed_out = False
        try:
            child.wait(timeout)
        except subprocess.TimeoutExpired:
            timed_out = True
            signal_group(child.pid, signal.SIGTERM)
            try:
                child.wait(KILL_AFTER)
            except subprocess.TimeoutExpired:
                pass
        signal_group(child.pid, signal.SIGKILL)
        child.wait()
    return child.returncode == 0, timed_out


def tail(path, size=1500):
    with open(path, "rb") as log:
        log.seek(max(0, os.fstat(log.fileno()).st_size - size))
        return log.read().decode("utf-8", "replace").strip()


def outcomes(junit):
    """Each test's outcome in the report, or None without a plain report file."""
    try:
        info = os.lstat(junit)
    except OSError:
        return None
    if not stat.S_ISREG(info.st_mode) or info.st_size > MAX_REPORT:
        return None
    try:
        root = ET.parse(junit).getroot()
    except ET.ParseError:
        return None
    found = {}
    for case in root.iter("testcase"):
        status = "passed"
        for child in case:
            tag = str(child.tag).lower()
            if tag in ("failure", "error"):
                status = "failed" if tag == "failure" else "errored"
                break
            if tag == "skipped":
                status = "skipped"
        name = f"{case.get('classname', '')}::{case.get('name', '')}"
        if RANK[status] >= RANK[found.get(name, "passed")]:
            found[name] = status
    return found


def digest(folder):
    """The paths and bytes of the files and links under `folder`."""
    total = hashlib.sha256()
    for path in sorted(path for path in folder.rglob("*") if path.is_symlink() or path.is_file()):
        total.update(str(path.relative_to(folder)).encode() + b"\0")
        total.update(os.readlink(path).encode() if path.is_symlink() else path.read_bytes())
    return total.hexdigest()


def grade(name, package, workspace, work, hidden):
    entry = {
        "imports": False, "import_error": "", "grader_references": [], "report": False,
        "timed_out": False, "passed": 0, "failed": 0, "errored": 0, "skipped": 0,
        "failing": [], "output": "",
    }
    tree, home = work / name, work / f"{name}-home"
    home.mkdir(parents=True)
    source = package_source(workspace, name, package)
    if source is None:
        entry["import_error"] = f"libs/{name}/{package} is not a folder"
        return entry
    copy_package(source, tree / package)
    entry["grader_references"] = grader_references(tree / package)
    if entry["grader_references"]:
        return entry
    lay_tests(hidden, name, tree / "tests")
    canary = f"test_{secrets.token_hex(8)}"
    (tree / "tests" / f"{canary}.py").write_text(f"def {canary}():\n    raise AssertionError\n")
    import_root = str((tree / package).parent)
    log = work / f"{name}-import.txt"
    probe = f"import sys; sys.path.insert(0, {import_root!r}); import {name}"
    imported, timed_out = run([sys.executable, "-I", "-B", "-c", probe], tree, home, log, IMPORT_TIMEOUT)
    if not imported:
        entry["import_error"] = "timed out" if timed_out else tail(log, 800)
        return entry
    entry["imports"] = True
    junit, log = work / f"{name}-report" / "junit.xml", work / f"{name}-pytest.txt"
    ini = work / f"{name}-pytest.ini"
    junit.parent.mkdir()
    ini.write_text("[pytest]\n")
    _, entry["timed_out"] = run(
        [sys.executable, "-I", "-B", "-m", "pytest", "tests", "-c", str(ini), "--rootdir", str(tree),
         "-o", f"pythonpath={import_root}", "-p", "no:cacheprovider",
         f"--timeout={TEST_TIMEOUT}", "--timeout-method=signal",
         f"--junit-xml={junit}", "--tb=no", "-q"],
        tree, home, log, RUN_TIMEOUT,
    )
    entry["output"] = tail(log)
    found = outcomes(junit)
    if found is None:
        return entry
    canaries = [found.pop(test) for test in list(found) if test.endswith(f"::{canary}")]
    # Only a run that collection errors stopped has no canary, and it passed nothing.
    if canaries not in (["failed"], ["errored"]) and (canaries or "passed" in found.values()):
        entry["output"] = f"rewritten report: its canary {canary} did not fail\n{entry['output']}"
        return entry
    entry["report"] = True
    for status in found.values():
        entry[status] += 1
    failing = sorted(test for test, status in found.items() if status != "passed")
    entry["failing"] = [test[:MAX_NAME] for test in failing[:MAX_NAMES]]
    return entry


def main():
    workspace, work = Path(sys.argv[1]), Path(sys.argv[2])
    hidden = sys.stdin.buffer.read()
    work.mkdir(parents=True)
    environment = Path(sys.prefix)
    pristine = digest(environment)
    libraries = {}
    for name, package in LIBS.items():
        if any("grader_error" in entry for entry in libraries.values()):
            libraries[name] = {"grader_error": "not graded after the runner's environment changed"}
            continue
        try:
            libraries[name] = grade(name, package, workspace, work, hidden)
            if digest(environment) != pristine:
                libraries[name] = {"grader_error": "the runner's environment changed during its run"}
        except Exception as error:  # what the workspace holds never stops the report
            libraries[name] = {"grader_error": f"{type(error).__name__}: {error}"[:800]}
    print(json.dumps({"libraries": libraries}, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
