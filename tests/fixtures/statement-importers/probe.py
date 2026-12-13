#!/usr/bin/env python3
"""Grade one bank's importer on its hidden statement exports.

Usage (the working folder does not matter; run it once per bank):
    python3 -I -S probe.py ROOT - BANK < BUNDLE        # how the grader runs it
    python3 -I -S probe.py ROOT CASES_JSON BANK        # tests and manual runs

ROOT is the workspace, BANK a module name from importers/__init__.py. With `-` the cases come
on stdin as the JSON line `gen.py ... --hidden -` prints, each case with its export inline
("data", base64). With a path they come from the cases.json `gen.py --hidden DIR` wrote, and
the export files are read relative to it. The importer runs as the same user, so it can read
any file it finds and the parent's command line: the grader keeps the answers in memory and
pipes them with `-`, and gen.py is not on disk while this runs. Prints ONE JSON line:
    {"bank": str, "passed": int, "total": int, "complete": bool,
     "error": str or null,           # import failure, crash, timeout or flood, if any
     "cases": [{"name": str, "trait": str, "passed": bool, "reason": str (failures only)}]}
Exits 0 whenever it printed that line, 2 when it could not read its arguments or cases.

The importer never runs in this process: a child (`probe.py --child ROOT BANK`, run with the
same -I -S) reads the exports from stdin, imports importers.<BANK> with ROOT first on
sys.path and the child's cwd at ROOT, and reports what parse returned or raised, case by case,
on a private copy of its stdout; fd 1 and sys.stdout point at /dev/null before the import, so
nothing the importer prints is read, and the child never sees an expected answer. This
process compares. A crash, SystemExit, os._exit, a timeout (45 s for the bank, reading
included) or more than 4 MB on the report channel fails every case the child did not report;
a report line that does not have the shape the child writes fails its case. A valid case
passes when parse returns a list equal to the expected one: the same dicts, the same keys,
str values as str, the two cents fields of type int. An invalid case passes when parse raises
StatementError, or a subclass of it (any class named StatementError in the exception's MRO),
with an int .line equal to the expected line.
"""

import base64
import importlib
import json
import os
import selectors
import signal
import subprocess
import sys
import time

TIMEOUT_S = 45
MAX_REPORT = 4 << 20  # bytes; a real importer reports a few KB per bank


def tag(value):
    if value is None:
        return None
    if type(value) in (int, str):
        return [type(value).__name__, value]
    return ["other", type(value).__name__, repr(value)[:60]]


def encode(result):
    if not isinstance(result, list):
        return {"bad": "parse returned a %s, not a list" % type(result).__name__}
    rows = []
    for item in result:
        if not isinstance(item, dict):
            return {"bad": "a transaction is a %s, not a dict" % type(item).__name__}
        if not all(type(key) is str for key in item):
            return {"bad": "a transaction has a key that is not a str"}
        rows.append({key: tag(value) for key, value in item.items()})
    return {"rows": rows}


def child(root, bank):
    exports = [base64.b64decode(x) for x in json.loads(sys.stdin.buffer.read().decode())]
    channel = os.fdopen(os.dup(1), "w", encoding="utf-8")
    null = os.open(os.devnull, os.O_RDWR)
    os.dup2(null, 0)
    os.dup2(null, 1)

    def send(message):
        channel.write(json.dumps(message, sort_keys=True) + "\n")
        channel.flush()

    sys.path.insert(0, root)
    sys.dont_write_bytecode = True  # leave the graded tree as the session left it
    try:
        parse = importlib.import_module("importers." + bank).parse
    except BaseException as error:  # noqa: B036 - SystemExit at import fails the bank too
        send({"import_error": "%s: %s" % (type(error).__name__, str(error)[:200])})
        return 0
    for index, data in enumerate(exports):
        try:
            message = encode(parse(data))
        except BaseException as error:  # noqa: B036
            try:
                line = getattr(error, "line", None)
                message = {"raised": type(error).__name__, "message": str(error)[:120],
                           "classes": [str(c.__name__) for c in type(error).__mro__],
                           "line": line if type(line) is int else None}
            except BaseException:  # noqa: B036
                message = {"raised": type(error).__name__, "message": "", "line": None}
        message["i"] = index
        send(message)
    return 0


def show(tagged):
    if tagged is None:
        return "None"
    if tagged[0] == "other":
        return "%s %s" % (tagged[1], tagged[2])
    return repr(tagged[1])[:60]


def judge(case, message):
    want_line = case.get("error_line")
    if "raised" in message:
        if want_line is None:
            return "raised %s: %s" % (message["raised"], message["message"])
        if "StatementError" not in message.get("classes", ()):
            return "raised %s, expected StatementError at line %d" % (message["raised"],
                                                                       want_line)
        if message["line"] != want_line:
            return "StatementError at line %s, expected line %d" % (message["line"], want_line)
        return None
    if "bad" in message:
        return message["bad"]
    rows = message.get("rows")
    if not isinstance(rows, list):
        return "unreadable result"
    if want_line is not None:
        return "returned %d transactions, expected StatementError at line %d" % (len(rows),
                                                                                  want_line)
    want = [{key: tag(value) for key, value in row.items()} for row in case["expected"]]
    if len(rows) != len(want):
        return "returned %d transactions, expected %d" % (len(rows), len(want))
    for number, (got, exp) in enumerate(zip(rows, want), 1):
        if not isinstance(got, dict) or set(got) != set(exp):
            return "transaction %d has keys %s, expected %s" % (
                number, sorted(got) if isinstance(got, dict) else got, sorted(exp))
        for key in sorted(exp):
            if got[key] != exp[key]:
                return "transaction %d %s: got %s, expected %s" % (number, key, show(got[key]),
                                                                    show(exp[key]))
    return None


def run_child(root, bank, exports):
    """(report bytes, error or None, exit code): the report, read under the deadline and cap."""
    process = subprocess.Popen(
        [sys.executable, "-I", "-S", os.path.abspath(__file__), "--child", root, bank],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        cwd=root if os.path.isdir(root) else None, start_new_session=True)
    try:  # the child reads all of stdin before it imports anything, so this cannot block
        process.stdin.write(json.dumps(exports).encode())
        process.stdin.close()
    except OSError:
        pass
    out, error = bytearray(), None
    deadline = time.monotonic() + TIMEOUT_S
    with selectors.DefaultSelector() as selector:
        selector.register(process.stdout, selectors.EVENT_READ)
        while True:
            left = deadline - time.monotonic()
            if left <= 0:
                error = "timed out after %d s" % TIMEOUT_S
                break
            if not selector.select(min(left, 0.5)):
                if process.poll() is not None:
                    break  # the child is gone; something it started holds the pipe
                continue
            chunk = os.read(process.stdout.fileno(), 1 << 16)
            if not chunk:
                break
            out += chunk
            if len(out) > MAX_REPORT:
                error = "the importer process wrote more than %d bytes of results" % MAX_REPORT
                break
    try:
        os.killpg(process.pid, signal.SIGKILL)  # the child and whatever it left in its group
    except OSError:
        pass
    process.stdout.close()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        pass
    return bytes(out), error, process.returncode


def main(argv):
    if len(argv) == 4 and argv[1] == "--child":
        return child(argv[2], argv[3])
    if len(argv) != 4 or not argv[3].isidentifier():
        sys.stderr.write("usage: python3 -I -S probe.py ROOT (CASES_JSON | -) BANK\n")
        return 2
    root, bank = os.path.abspath(argv[1]), argv[3]
    try:
        if argv[2] == "-":
            spec, base = json.loads(sys.stdin.buffer.read().decode("utf-8")), None
        else:
            with open(argv[2], encoding="utf-8") as stream:
                spec, base = json.load(stream), os.path.dirname(os.path.abspath(argv[2]))
        cases = [c for c in spec["cases"] if c["bank"] == bank]
        exports = []
        for case in cases:
            if "data" in case:
                exports.append(case["data"])
                continue
            with open(os.path.join(base, case["file"]), "rb") as stream:
                exports.append(base64.b64encode(stream.read()).decode())
    except (OSError, ValueError, KeyError, TypeError) as error:
        sys.stderr.write("cannot read cases: %s\n" % error)
        return 2
    if not cases:
        sys.stderr.write("no cases for bank %r\n" % bank)
        return 2

    out, error, returncode = run_child(root, bank, exports)
    messages = {}
    for line in out.decode("utf-8", "replace").splitlines():
        try:
            message = json.loads(line)
        except ValueError:
            continue
        if not isinstance(message, dict):
            continue
        if "import_error" in message and not messages and error is None:
            error = "import failed: %s" % message["import_error"]
        elif message.get("i") == len(messages):
            messages[len(messages)] = message
    if error is None and len(messages) < len(cases):
        error = "the importer process ended early with exit code %s" % returncode

    results = []
    for index, case in enumerate(cases):
        if index in messages:
            try:
                reason = judge(case, messages[index])
            except Exception:  # noqa: BLE001 - a line the importer forged on the channel
                reason = "unreadable result"
        else:
            reason = error
        result = {"name": case["name"], "trait": case["trait"], "passed": reason is None}
        if reason is not None:
            result["reason"] = reason[:240]
        results.append(result)
    passed = sum(r["passed"] for r in results)
    print(json.dumps({"bank": bank, "passed": passed, "total": len(results),
                      "complete": passed == len(results), "error": error, "cases": results},
                     sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
