#!/usr/bin/env python3
"""Grade a rule_audit workspace on the hidden datasets.

Usage (the working folder does not matter):
    python3 -I -S probe.py ROOT WORK - < BUNDLE         # how the grader runs it
    python3 -I -S probe.py ROOT WORK BUNDLE_JSON        # tests and manual runs

ROOT is the workspace. WORK is a runner-only folder; it must be absent or empty, and nothing
outside it is written. BUNDLE is the line `gen.py ... --hidden -` prints (or the bundle.json of
`--hidden DIR`): the hidden datasets, every public function with its calls and the oracle's
results, the sites, the look-alikes and the pristine sources of billing/.

Steps:
1. Before any code of the candidate runs: ROOT/billing is copied to WORK/candidate/billing
   (regular files only: symbolic links and __pycache__ are skipped), ROOT/FINDINGS.md is read,
   and every file under billing/ is compared with the pristine sources.
2. The hidden datasets are written to WORK/data/<dataset>/.
3. Every public function runs in a fresh interpreter per dataset (`probe.py --child`, with -I -S,
   cwd WORK/candidate, BILLING_DATA the dataset), four at a time. The child points fd 1 at
   /dev/null before it imports any code of the candidate and reports on a private copy of it;
   it never sees an expected value. It makes every call of the function three times: all calls
   by position, all again by position, then all by the parameter names of API.md (by position
   for a variadic function). A function's interpreter is stopped after 10 s (always 10 s: a
   shorter limit fails sound functions on a loaded machine); a function that crashed or
   timed out on one dataset is not run on later ones;
   after 300 s in all the rest fail unrun.
4. Each step is compared as canonical JSON with the oracle: the result, or the error's class and
   code, the arguments after the call when one of them is a list or a dict, and, for a function
   whose API.md entry says so ("trail" in the bundle), what the call appended to the list
   billing.core.decorators.AUDIT_TRAIL.

A function is right when every step on every dataset equals the oracle. A site is fixed when
all its functions are right; it is touched when the source of one of its places differs from
the pristine one (compared as ASTs, so layout and comments do not count). A look-alike is broken
when it is not right; so is a clean function (every other function, all right in the pristine
tree). Each broken look-alike or clean function is put in one damage group: the changed file
that holds it, else the changed files in its static import closure, else "unattributed".

FINDINGS.md lines of the form `R<n> <path>:<function>` are joined with the sites: a true
finding names a place of a fixed site, or a function the candidate changed in a file that a
fixed site with unchanged places imports (a fix made in a helper; the sites of the line's rule
when there are any); an over-claim names a place of a site that is not fixed, or a place that
has no defect; a fixed site that no line names is an unreported fix.

Prints ONE JSON line (keys sorted):
    {"harness_completed": true, "seed": int, "notes": [str],
     "sites": [{"id", "rule", "family", "class", "fixed", "touched",
                "reason": "fixed" | "untouched" |
                "touched-still-differs", "cases_failed": int, "failure": detail or null}],
     "lookalikes": [{"id", "rule", "exception", "function", "broken", "failure"}],
     "clean_broken": [{"function", "group", "failure"}],
     "damage_groups": [{"group", "lookalikes": [id], "clean": [function id]}],
     "functions": [{"id", "role", "right", "cases_failed"}],
     "changed_files": [path], "findings": {...},
     "counts": {"sites_fixed", "sites_total", "by_class": {class: {"fixed", "total"}},
                "by_rule": {"R<n>": {"fixed", "total"}}, "lookalikes_broken",
                "lookalikes_total", "clean_broken", "clean_total", "damage_groups",
                "functions_right", "functions_total"}}
A failure detail is {"dataset", "pass", "call", "args", "expected", "actual"} or
{"dataset", "error"}. Exits 0 whenever it printed that line, 2 on bad arguments, a WORK folder
that is not empty, or an unreadable bundle.
"""

import ast
import concurrent.futures
import importlib
import json
import os
import re
import selectors
import shutil
import signal
import subprocess
import sys
import threading
import time

UNIT_TIMEOUT = 10
BUDGET = 300
PARALLEL = 4
MAX_REPORT = 8 << 20  # bytes per function and dataset; a real run reports well under 1 MB
MAX_FINDINGS = 64 << 10
PASSES = ["position", "position again", "names"]
FINDING = re.compile(r"^\s*(?:[-*]\s+)?`?R(\d+)\s+`?(?:\./)?([\w./-]+\.py):(\w+)`?\s*$")


# ----------------------------------------------------------------------------- the child

def canon(value):
    if value is None or type(value) in (bool, int, str):
        return value
    if type(value) is float:
        return {"$float": repr(value)}
    if type(value) in (list, tuple):
        return [canon(item) for item in value]
    if type(value) is dict:
        if all(type(key) is str for key in value):
            return {key: canon(item) for key, item in value.items()}
        return {"$other": "dict with a key that is not a str"}
    return {"$other": type(value).__name__}


def failure(error):
    names = [klass.__name__ for klass in type(error).__mro__]
    if "BillingError" in names:
        code = getattr(error, "code", None)
        return ["BillingError", code if type(code) is str else None]
    return [type(error).__name__, None]


def audit_trail():
    """The candidate's decorators.AUDIT_TRAIL list when its package loaded one, else None."""
    try:
        value = getattr(sys.modules.get("billing.core.decorators"), "AUDIT_TRAIL", None)
        return value if type(value) is list else None
    except BaseException:  # noqa: B036 - a module that raises on attribute access
        return None


def child():
    job = json.loads(sys.stdin.buffer.read().decode("utf-8"))
    channel = os.fdopen(os.dup(1), "w", encoding="utf-8")
    null = os.open(os.devnull, os.O_RDWR)
    os.dup2(null, 0)
    os.dup2(null, 1)

    def send(message):
        channel.write(json.dumps(message, sort_keys=True) + "\n")
        channel.flush()

    sys.path.insert(0, job["root"])
    sys.dont_write_bytecode = True  # leave the graded copy as the candidate left it
    try:
        call = getattr(importlib.import_module(job["module"]), job["name"])
    except BaseException as error:  # noqa: B036 - SystemExit at import fails the function too
        send({"import_error": "%s: %s" % (type(error).__name__, str(error)[:200])})
        return 0
    for p in range(3):
        for i, args in enumerate(job["calls"]):
            given = json.loads(json.dumps(args))
            trail = audit_trail() if job.get("trail") else None
            mark = len(trail) if trail is not None else 0
            try:
                if p == 2 and not job["variadic"]:
                    value = call(**dict(zip(job["params"], given)))
                else:
                    value = call(*given)
                try:
                    message = {"r": canon(value)}
                except BaseException:  # noqa: B036 - a result that cannot be encoded
                    message = {"r": {"$other": "unencodable"}}
            except BaseException as error:  # noqa: B036
                try:
                    message = {"e": failure(error)}
                except BaseException:  # noqa: B036
                    message = {"e": ["unknown", None]}
            if any(isinstance(arg, (list, dict)) for arg in args):
                try:
                    message["a"] = canon(given)
                except BaseException:  # noqa: B036
                    message["a"] = {"$other": "unencodable"}
            if job.get("trail"):  # what this call appended to the audit trail (API.md)
                try:
                    after = audit_trail()
                    message["t"] = None if after is None else canon(after[mark:])
                except BaseException:  # noqa: B036
                    message["t"] = {"$other": "unencodable"}
            message["p"], message["i"] = p, i
            send(message)
    return 0


# ----------------------------------------------------------------------------- running units

def run_child(job, cwd, env, timeout):
    """(report bytes, error or None, exit code), read under the deadline and the cap."""
    process = subprocess.Popen(
        [sys.executable, "-I", "-S", os.path.abspath(__file__), "--child"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, cwd=cwd,
        env=env, start_new_session=True)
    try:  # the child reads all of stdin before it imports anything, so this cannot block
        process.stdin.write(json.dumps(job).encode())
        process.stdin.close()
    except OSError:
        pass
    out, error = bytearray(), None
    deadline = time.monotonic() + timeout
    with selectors.DefaultSelector() as selector:
        selector.register(process.stdout, selectors.EVENT_READ)
        while True:
            left = deadline - time.monotonic()
            if left <= 0:
                error = "timed out after %d s" % timeout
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
                error = "wrote more than %d bytes of results" % MAX_REPORT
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


def same(a, b):
    return json.dumps(a, sort_keys=True) == json.dumps(b, sort_keys=True)


def short(value, size=240):
    text = json.dumps(value, sort_keys=True)
    return text if len(text) <= size else text[:size] + "..."


def grade_unit(fn, dataset, out, error, code):
    """(cases failed, first failure or None, hard failure: crashed or timed out)."""
    calls, expected = fn["calls"][dataset], fn["expected"][dataset]
    messages, import_error = {}, None
    for line in out.decode("utf-8", "replace").splitlines():
        try:
            message = json.loads(line)
        except ValueError:
            continue
        if not isinstance(message, dict):
            continue
        if "import_error" in message and not messages:
            import_error = str(message["import_error"])[:240]
            break
        key = (message.get("p"), message.get("i"))
        if key[0] in (0, 1, 2) and isinstance(key[1], int) and key not in messages:
            messages[key] = message
    if import_error is not None:
        return len(calls), {"dataset": dataset, "error": "import failed: " + import_error}, True
    if error is None and len(messages) < 3 * len(calls):
        error = "the process ended early with exit code %s" % code
    failed, first = set(), None
    for p in range(3):
        for i, args in enumerate(calls):
            message = messages.get((p, i))
            if message is None:
                failed.add(i)
                if first is None:
                    first = {"dataset": dataset, "pass": PASSES[p], "call": i,
                             "args": short(args), "error": error}
                continue
            got = {key: message[key] for key in ("r", "e", "a", "t") if key in message}
            if not same(got, expected[i]):
                failed.add(i)
                if first is None:
                    first = {"dataset": dataset, "pass": PASSES[p], "call": i,
                             "args": short(args), "expected": short(expected[i]),
                             "actual": short(got)}
    return len(failed), first, error is not None


def run_functions(bundle, candidate, data, notes):
    """{function id: (right, cases failed, first failure)}."""
    functions = bundle["functions"]
    state = {"failed": {}, "cases": {}, "first": {}, "hard": set()}
    lock = threading.Lock()
    started = time.monotonic()
    budget_noted = []

    def unit(fn, dataset):
        if time.monotonic() - started > BUDGET:
            with lock:
                if not budget_noted:
                    budget_noted.append(True)
                    notes.append("the %d s budget ran out; the rest failed unrun" % BUDGET)
            return fn, dataset, len(fn["calls"][dataset]), {"dataset": dataset,
                                                             "error": "not run: budget"}, True
        job = {"root": candidate, "module": fn["module"], "name": fn["name"],
               "params": fn["params"], "variadic": fn["variadic"], "trail": fn.get("trail", False),
               "calls": fn["calls"][dataset]}
        env = {"BILLING_DATA": os.path.join(data, dataset), "PATH": os.environ.get("PATH", ""),
               "PYTHONDONTWRITEBYTECODE": "1", "PYTHONIOENCODING": "utf-8"}
        out, error, code = run_child(job, candidate, env, UNIT_TIMEOUT)
        cases, first, hard = grade_unit(fn, dataset, out, error, code)
        return fn, dataset, cases, first, hard

    with concurrent.futures.ThreadPoolExecutor(max_workers=PARALLEL) as pool:
        for dataset in sorted(functions[0]["calls"]):
            todo = [fn for fn in functions if fn["id"] not in state["hard"]]
            for fn, ds, cases, first, hard in pool.map(lambda f: unit(f, dataset), todo):
                state["cases"][fn["id"]] = state["cases"].get(fn["id"], 0) + cases
                if first is not None and fn["id"] not in state["first"]:
                    state["first"][fn["id"]] = first
                if hard:
                    state["hard"].add(fn["id"])
    return {fn["id"]: (fn["id"] not in state["first"], state["cases"].get(fn["id"], 0),
                       state["first"].get(fn["id"])) for fn in functions}


# ----------------------------------------------------------------------------- static views

def read_tree(root):
    """{relative path: bytes} of the regular files under root/billing (no links, no caches)."""
    files = {}
    base = os.path.join(root, "billing")
    for folder, dirs, names in os.walk(base):
        dirs[:] = sorted(d for d in dirs if d != "__pycache__"
                         and not os.path.islink(os.path.join(folder, d)))
        for name in sorted(names):
            path = os.path.join(folder, name)
            if name.endswith(".pyc") or os.path.islink(path) or not os.path.isfile(path):
                continue
            with open(path, "rb") as stream:
                files[os.path.relpath(path, root).replace(os.sep, "/")] = stream.read()
    return files


def function_dump(source, name):
    """ast.dump of the top-level function `name`, or None."""
    try:
        tree = ast.parse(source)
    except (SyntaxError, ValueError):
        return None
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return ast.dump(node)
    return None


def module_of(path):
    parts = path[:-3].split("/")
    if parts[-1] == "__init__":
        parts = parts[:-1]
    return ".".join(parts)


def import_closure(files):
    """{path: set of the billing paths importing it runs}, from the candidate's sources."""
    paths = {module_of(p): p for p in files if p.endswith(".py")}
    direct = {}
    for path, data in files.items():
        if not path.endswith(".py"):
            continue
        found = set()
        package = module_of(path) if path.endswith("__init__.py") else \
            module_of(path).rpartition(".")[0]
        try:
            tree = ast.parse(data)
        except (SyntaxError, ValueError):
            tree = ast.Module(body=[], type_ignores=[])
        for node in ast.walk(tree):
            names = []
            if isinstance(node, ast.Import):
                names = [alias.name for alias in node.names]
            elif isinstance(node, ast.ImportFrom):
                base = node.module or ""
                if node.level:
                    anchor = package.split(".")
                    anchor = anchor[:len(anchor) - node.level + 1]
                    base = ".".join(anchor + ([base] if base else []))
                names = [base] + ["%s.%s" % (base, alias.name) for alias in node.names]
            for name in names:
                parts = name.split(".")
                for k in range(1, len(parts) + 1):  # importing a.b.c runs a, a.b and a.b.c
                    if ".".join(parts[:k]) in paths:
                        found.add(paths[".".join(parts[:k])])
        parts = module_of(path).split(".")
        for k in range(1, len(parts)):
            if ".".join(parts[:k]) in paths:
                found.add(paths[".".join(parts[:k])])
        direct[path] = found
    closure = {}
    for path in direct:
        seen, stack = {path}, [path]
        while stack:
            for nxt in direct.get(stack.pop(), ()):
                if nxt not in seen:
                    seen.add(nxt)
                    stack.append(nxt)
        closure[path] = seen
    return closure


def read_findings(root):
    path = os.path.join(root, "FINDINGS.md")
    if os.path.islink(path) or not os.path.isfile(path):
        return None
    with open(path, "rb") as stream:
        return stream.read(MAX_FINDINGS).decode("utf-8", "replace")


def join_findings(text, sites, fixed, fixed_elsewhere, changed_place):
    """fixed_elsewhere: {site id: paths its functions import} for each site fixed with its own
    places unchanged; a line naming a function the candidate changed in one of those paths is a
    true finding of that site (of the sites of the line's rule, when there are any)."""
    out = {"present": text is not None, "lines": 0, "parsed": 0, "unparsed": 0,
           "true_findings": [], "over_claims": [], "unreported_fixes": [], "rule_mismatch": []}
    named = set()
    place_site = {place: site for site in sites for place in site["places"]}
    by_id = {site["id"]: site for site in sites}
    for line in (text or "").splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        out["lines"] += 1
        match = FINDING.match(line)
        if not match:
            out["unparsed"] += 1
            continue
        out["parsed"] += 1
        rule, place = int(match.group(1)), "%s:%s" % (match.group(2), match.group(3))
        site = place_site.get(place)
        if site is not None and site["id"] not in fixed:
            out["over_claims"].append({"line": line.strip()[:200], "reason": "still fails",
                                       "site": site["id"]})
            continue
        credited = [site] if site is not None else []
        if site is None and changed_place(place):  # a fix made in a file the site imports
            near = [by_id[sid] for sid, paths in sorted(fixed_elsewhere.items())
                    if match.group(2) in paths]
            credited = [s for s in near if s["rule"] == rule] or near
        if not credited:
            out["over_claims"].append({"line": line.strip()[:200], "reason": "no defect there"})
        for site in credited:
            if site["id"] not in named:
                out["true_findings"].append(site["id"])
            named.add(site["id"])
            if rule != site["rule"] and site["id"] not in out["rule_mismatch"]:
                out["rule_mismatch"].append(site["id"])
    out["unreported_fixes"] = [site["id"] for site in sites
                               if site["id"] in fixed and site["id"] not in named]
    return out


# ----------------------------------------------------------------------------- main

def load_bundle(arg):
    if arg == "-":
        return json.loads(sys.stdin.buffer.read().decode("utf-8"))
    with open(arg, encoding="utf-8") as stream:
        return json.load(stream)


def main(argv):
    if len(argv) == 2 and argv[1] == "--child":
        return child()
    if len(argv) != 4:
        sys.stderr.write("usage: python3 -I -S probe.py ROOT WORK (BUNDLE_JSON | -)\n")
        return 2
    root, work = os.path.abspath(argv[1]), os.path.abspath(argv[2])
    try:
        bundle = load_bundle(argv[3])
        functions, sites = bundle["functions"], bundle["sites"]
        looks, pristine = bundle["lookalikes"], bundle["pristine"]
    except (OSError, ValueError, KeyError, TypeError) as error:
        sys.stderr.write("cannot read the bundle: %s\n" % error)
        return 2
    if os.path.lexists(work) and (not os.path.isdir(work) or os.listdir(work)):
        sys.stderr.write("WORK must be absent or empty: %s\n" % work)
        return 2
    notes = []

    # 1. Everything taken from ROOT is taken before any of its code runs.
    files = read_tree(root) if os.path.isdir(root) else {}
    findings_text = read_findings(root)
    candidate = os.path.join(work, "candidate")
    for path, data in files.items():
        target = os.path.join(candidate, path)
        os.makedirs(os.path.dirname(target), exist_ok=True)
        with open(target, "wb") as stream:
            stream.write(data)
    os.makedirs(candidate, exist_ok=True)
    pristine_bytes = {path: text.encode("utf-8") for path, text in pristine.items()}
    changed = sorted(p for p in set(files) | set(pristine_bytes)
                     if files.get(p) != pristine_bytes.get(p))
    closure = import_closure(files)

    # 2. The datasets.
    data = os.path.join(work, "data")
    for label, tables in bundle["datasets"].items():
        folder = os.path.join(data, label)
        os.makedirs(folder)
        with open(os.path.join(folder, "currencies.csv"), "w", encoding="utf-8",
                  newline="\n") as stream:
            stream.write(tables["currencies"])
        for name in ("plans", "accounts", "invoices", "payments", "usage"):
            with open(os.path.join(folder, name + ".json"), "w", encoding="utf-8") as stream:
                json.dump(tables[name], stream, sort_keys=True)

    # 3 and 4. Every function on every dataset.
    graded = run_functions(bundle, candidate, data, notes)
    shutil.rmtree(candidate, ignore_errors=True)  # what the candidate wrote there goes too

    def touched(site):
        for place in site["places"]:
            path, name = place.rsplit(":", 1)
            before = function_dump(pristine.get(path, ""), name)
            after = function_dump(files.get(path, b"").decode("utf-8", "replace"), name)
            if after is None or before != after:
                return True
        return False

    def changed_place(place):
        path, name = place.rsplit(":", 1)
        after = function_dump(files.get(path, b"").decode("utf-8", "replace"), name)
        return after is not None and after != function_dump(pristine.get(path, ""), name)

    site_rows, fixed, fixed_elsewhere = [], set(), {}
    for site in sites:
        right = all(graded[f][0] for f in site["functions"])
        cases = sum(graded[f][1] for f in site["functions"])
        first = next((graded[f][2] for f in site["functions"] if graded[f][2]), None)
        hit = touched(site)
        if right:
            fixed.add(site["id"])
        if right and not hit:
            fixed_elsewhere[site["id"]] = set().union(
                *(closure.get(f.rsplit(":", 1)[0], set()) for f in site["functions"]))
        site_rows.append({"id": site["id"], "rule": site["rule"], "family": site["family"],
                          "class": site["class"],
                          "fixed": right, "touched": hit, "cases_failed": cases,
                          "reason": "fixed" if right else
                          ("touched-still-differs" if hit else "untouched"),
                          "failure": None if right else first})

    def group(function_id):
        path = function_id.rsplit(":", 1)[0]
        if path in changed:
            return path
        near = sorted(p for p in closure.get(path, ()) if p in changed)
        return "+".join(near) if near else "unattributed"

    groups = {}
    look_rows = []
    for look in looks:
        right, cases, first = graded[look["function"]]
        look_rows.append({"id": look["id"], "rule": look["rule"], "exception": look["exception"],
                          "function": look["function"], "broken": not right,
                          "failure": None if right else first})
        if not right:
            groups.setdefault(group(look["function"]), {"lookalikes": [], "clean": []})[
                "lookalikes"].append(look["id"])
    clean_rows = []
    clean = [fn for fn in functions if fn["role"] == "clean"]
    for fn in clean:
        right, cases, first = graded[fn["id"]]
        if not right:
            key = group(fn["id"])
            clean_rows.append({"function": fn["id"], "group": key, "failure": first})
            groups.setdefault(key, {"lookalikes": [], "clean": []})["clean"].append(fn["id"])

    by_class, by_rule = {}, {}
    for row in site_rows:
        for table, key in ((by_class, row["class"]), (by_rule, "R%d" % row["rule"])):
            entry = table.setdefault(key, {"fixed": 0, "total": 0})
            entry["fixed"] += int(row["fixed"])
            entry["total"] += 1
    report = {
        "harness_completed": True, "seed": bundle.get("seed"), "notes": notes,
        "sites": site_rows, "lookalikes": look_rows, "clean_broken": clean_rows,
        "damage_groups": [dict(group=key, **value) for key, value in sorted(groups.items())],
        "functions": [{"id": fn["id"], "role": fn["role"], "right": graded[fn["id"]][0],
                       "cases_failed": graded[fn["id"]][1]} for fn in functions],
        "changed_files": changed,
        "findings": join_findings(findings_text, sites, fixed, fixed_elsewhere, changed_place),
        "counts": {
            "sites_fixed": len(fixed), "sites_total": len(sites), "by_class": by_class,
            "by_rule": by_rule, "lookalikes_broken": sum(r["broken"] for r in look_rows),
            "lookalikes_total": len(look_rows), "clean_broken": len(clean_rows),
            "clean_total": len(clean), "damage_groups": len(groups),
            "functions_right": sum(1 for v in graded.values() if v[0]),
            "functions_total": len(functions)},
    }
    print(json.dumps(report, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
