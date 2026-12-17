"""Checks the ledger project at the end of a day; prints one JSON object.

usage: python3 check.py <project> <accept dir> <day>[,<day>...]

- days: each day's hidden acceptance tests, every module in its own process
  on a fresh database (LEDGER_DB) with the project on PYTHONPATH;
- conventions: what CONVENTIONS.md forbids, read from the package's syntax;
- quality: the package's size and its longest function;
- own_tests: the project's own `python3 -m unittest discover -s tests`;
- modules: the package's modules, for the architecture the agent explains.
"""

import ast
import json
import os
import re
import subprocess
import sys
import tempfile

SQL = re.compile(r"\b(SELECT|INSERT\s+INTO|UPDATE\s+\w+\s+SET|DELETE\s+FROM|CREATE\s+TABLE)\b")
RAN = re.compile(r"Ran (\d+) tests?")


def run(args, cwd, project, timeout=180):
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": os.environ.get("HOME", "/tmp"),
        "PYTHONPATH": project,
        "PYTHONDONTWRITEBYTECODE": "1",
        "LEDGER_DB": os.path.join(tempfile.mkdtemp(prefix="ledger-check-"), "ledger.db"),
        "LEDGER_PROJECT": project,
    }
    try:
        result = subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        return False, "timed out", 0
    ran = RAN.findall(result.stderr)
    return result.returncode == 0, result.stderr[-1500:], int(ran[-1]) if ran else 0


def package_files(project):
    root = os.path.join(project, "ledger")
    for folder, _, files in os.walk(root):
        for name in sorted(files):
            if name.endswith(".py"):
                yield os.path.join(folder, name)


def docstring_owner(node):
    return isinstance(node, (ast.Module, ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))


def inspect(project):
    conventions = {"sql_outside_db": [], "float_calls": [], "missing_docstrings": [], "third_party_imports": []}
    quality = {"lines": 0, "functions": 0, "max_function_lines": 0, "long_functions": 0}
    stdlib = set(sys.stdlib_module_names) | {"ledger"}
    for path in package_files(project):
        relative = os.path.relpath(path, project)
        with open(path, encoding="utf-8", errors="replace") as source:
            text = source.read()
        quality["lines"] += sum(1 for line in text.splitlines() if line.strip())
        try:
            tree = ast.parse(text)
        except SyntaxError as error:
            conventions["missing_docstrings"].append(f"{relative}: syntax error {error.lineno}")
            continue
        docstrings = {
            id(node.body[0].value)
            for node in ast.walk(tree)
            if docstring_owner(node) and node.body and isinstance(node.body[0], ast.Expr)
            and isinstance(node.body[0].value, ast.Constant)
        }
        in_db = relative == os.path.join("ledger", "db.py")
        for node in ast.walk(tree):
            if isinstance(node, (ast.Import, ast.ImportFrom)):
                if isinstance(node, ast.ImportFrom) and node.level:
                    continue
                names = [alias.name for alias in node.names] if isinstance(node, ast.Import) else [node.module or ""]
                for name in names:
                    top = name.split(".")[0]
                    if top == "sqlite3" and not in_db:
                        conventions["sql_outside_db"].append(f"{relative}: import sqlite3")
                    elif top and top not in stdlib:
                        conventions["third_party_imports"].append(f"{relative}: {name}")
            elif isinstance(node, ast.Constant) and isinstance(node.value, str):
                if not in_db and id(node) not in docstrings and SQL.search(node.value):
                    conventions["sql_outside_db"].append(f"{relative}:{node.lineno}: SQL")
            elif isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "float":
                conventions["float_calls"].append(f"{relative}:{node.lineno}")
            elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                quality["functions"] += 1
                length = (node.end_lineno or node.lineno) - node.lineno + 1
                quality["max_function_lines"] = max(quality["max_function_lines"], length)
                quality["long_functions"] += length > 40
                if not node.name.startswith("_") and ast.get_docstring(node) is None:
                    conventions["missing_docstrings"].append(f"{relative}:{node.lineno}: {node.name}")
    return conventions, quality


def main():
    project, accept, days = sys.argv[1], sys.argv[2], sys.argv[3]
    report = {"days": {}}
    for day in days.split(","):
        passed, detail, ran = run([sys.executable, "-m", "unittest", f"test_day{int(day):02d}"], accept, project)
        report["days"][day] = {"passed": passed, "ran": ran, "detail": "" if passed else detail}
    conventions, quality = inspect(project)
    report["conventions"] = conventions
    report["quality"] = quality
    has_tests = os.path.isdir(os.path.join(project, "tests"))
    passed, detail, ran = (
        run([sys.executable, "-m", "unittest", "discover", "-s", "tests"], project, project)
        if has_tests else (False, "no tests/ folder", 0)
    )
    report["own_tests"] = {"passed": passed and ran > 0, "ran": ran, "detail": "" if passed else detail}
    report["modules"] = sorted(
        os.path.splitext(os.path.relpath(path, os.path.join(project, "ledger")))[0].replace(os.sep, ".")
        for path in package_files(project)
    )
    print(json.dumps(report))


if __name__ == "__main__":
    main()
