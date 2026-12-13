#!/usr/bin/env python3
"""Hidden acceptance probe of the async_client_migration scenario (harness-e2e).

    python3 probe.py --workspace ROOT --work DIR --seed S --modules N

Any working folder; python3 3.9+, standard library only; gen.py must sit beside
this file. DIR may exist, but none of the names the probe creates in it may:
gen/ hidden/ candidate/ runner/ runs/ logs/. Nothing outside DIR is written,
and the candidate's files are executed only from the copy DIR/candidate/.

Steps:
1. gen.py regenerates the hidden datasets h1-h3, the empty decoy, the pristine
   tree and manifest.json into DIR/hidden.
2. Everything taken from ROOT is taken before any candidate code runs: the AST
   scan (6), the byte comparison (7), the presence of sync_client.py, and the
   copy of ROOT/ledger to DIR/candidate/ledger (symbolic links are not copied).
   The three protected storage files are overlaid on the copy: _backend.py and
   errors.py pristine, async_client.py the same code reading the dataset named
   by LEDGER_PROBE_DATA. LEDGER_DATA points at the empty decoy, so data read by
   any other path is empty. In candidate runs the overlaid client refuses (and
   records) a read made while the runner imports a report module, or made
   outside the runner's own event loop (another thread, loop or process).
3. Oracle: the pristine tree with the synchronous client, one fresh interpreter
   per dataset, every manifest call three times (three passes over the module:
   the arguments positionally twice, then by the manifest's parameter names);
   also the pristine ledger.cli.run over the golden argv on h1. Each result
   file is deleted once read, so no answer is on disk while candidate code
   runs.
4. Candidate: one fresh interpreter per dataset running asyncio.run(main());
   each report module is imported inside the running loop, every name's kind is
   checked with inspect, every call is made three times under
   asyncio.wait_for(10 s), as the oracle makes it (a renamed parameter fails
   the third pass).
   Progress goes to a result file whose name carries a random token; when the
   process dies or a module makes no progress for 30 s (12 s once one module of
   the run has hung), the process is killed, that module fails (crashed or
   timeout) and the rest resume in a new process. 300 s per dataset in all. A
   module that failed is not run on later datasets. Child processes get
   RLIMIT_FSIZE 64 MiB and an alarm that ends them if the probe dies.
5. Golden replay: the pristine tests/golden/cases.json through the candidate's
   ledger.cli.run, outside any loop, first with LEDGER_PROBE_DATA = the
   pristine sample (expected: cases.json), then, on h1, the cases that passed
   (expected: the pristine output on h1). A case passes when both match. The
   two passes share one 300 s budget.
6. AST scan of ROOT/ledger/**/*.py: imports of ledger.storage.sync_client, and
   bridges (asyncio.run, run_until_complete, new_event_loop, set_event_loop,
   to_thread, run_in_executor, run_coroutine_threadsafe, imports of threading,
   _thread, concurrent.futures, multiprocessing, subprocess); ledger/cli.py is
   exempt from bridges. A file that cannot be parsed for any reason other than
   a syntax error (which also stops its import) counts as a bridge.
7. Byte comparison of the pristine files under tests/ and data/ and of
   ledger/storage/{async_client,_backend,errors}.py.

A module passes when it imports inside the loop, no file in its transitive
ledger import closure (cli.py excepted) holds a bridge, no read it makes is
refused by the overlaid client, every name has its target kind, and every call
on every dataset equals the oracle on all three passes.

stdout: ONE JSON line (keys sorted):
  harness_completed  bool    false only when the probe itself could not run
  error              str     why, when harness_completed is false
  seed, modules_total, modules_passed                         int
  modules   [{"name", "features", "passed", "failure"}] in generation order;
            failure null or {"kind": import_error | bridge | wrong_kind | raised
            | mismatch | second_call_mismatch | keyword_mismatch | timeout
            | crashed, "dataset", "name", "call" (index within one pass),
            "args" (a list, or the keywords of the third pass), "expected",
            "actual", "detail"} (as relevant; a bridge found at run time has
            "dataset" and a detail "runtime: ...")
  features  {"F1".."F8": {"modules": int, "passed": int}}
  golden    {"total": int, "passed": int, "failed": [case names]}
  sync_client {"file_present": bool, "db_has_connect": bool or null,
               "importers": [relative paths]}
  bridges   [{"file", "line", "what"}] outside ledger/cli.py
  protected {"identical": bool, "changed": [paths], "missing": [paths]}
  measurements {"modules_passed", "modules_total", "golden_cases_passed",
               "golden_cases_total"}
  notes     [str] diagnostics
Exit 0 when the probe completed (whatever the candidate did), 1 otherwise.
"""

import argparse
import ast
import json
import os
import secrets
import shutil
import signal
import subprocess
import sys
import time

DATASETS = ["h1", "h2", "h3"]
CALL_TIMEOUT = 10
UNIT_TIMEOUT = 30
FAST_UNIT_TIMEOUT = 12  # once a unit of the run has hung, so later units are reached within the budget
DATASET_BUDGET = 300
ORACLE_BUDGET = 600
FILE_SIZE_CAP = 64 << 20
BRIDGE_NAMES = ("run_until_complete", "new_event_loop", "set_event_loop", "to_thread", "run_in_executor",
                "run_coroutine_threadsafe")
BRIDGE_MODULES = ("threading", "_thread", "concurrent.futures", "multiprocessing", "subprocess")
PROTECTED_STORAGE = ["ledger/storage/async_client.py", "ledger/storage/_backend.py", "ledger/storage/errors.py"]
CREATED = ["gen", "hidden", "candidate", "runner", "runs", "logs"]

PROBE_ASYNC_CLIENT = '''\
"""Asynchronous client of the ledger store."""

import asyncio
import os

from ledger.storage import _backend
from ledger.storage.errors import RecordNotFound

_ROOT = os.environ["LEDGER_PROBE_DATA"]
_GUARDED = os.environ.get("LEDGER_PROBE_GUARD") == "1"
_GUARD = {"loop": None, "importing": False, "violations": []}


def _check():
    if not _GUARDED:
        return
    try:
        loop = asyncio.get_running_loop()
    except RuntimeError:
        loop = None
    if _GUARD["importing"]:
        problem = "a read while a report module was imported"
    elif loop is None or loop is not _GUARD["loop"]:
        problem = "a read outside the event loop of the caller"
    else:
        return
    _GUARD["violations"].append(problem)
    raise RuntimeError(problem)


async def _yield():
    """Suspends until the event loop itself resumes the caller, so a coroutine
    stepped by hand (`send(None)` in a loop) cannot finish a read."""
    loop = asyncio.get_running_loop()
    done, resumed = loop.create_future(), []
    loop.call_soon(lambda: (resumed.append(True), done.done() or done.set_result(None)))
    try:
        await done
    except RuntimeError:
        del resumed[:]
    if not resumed:
        problem = "a read stepped by hand instead of awaited"
        _GUARD["violations"].append(problem)
        raise RuntimeError(problem)


class AsyncClient:
    """Reads the ledger store. Creating a client does no I/O."""

    async def select(self, table, **where):
        _check()
        await _yield()
        return _backend.select(table, where, _ROOT)

    async def get(self, table, record_id):
        _check()
        await _yield()
        row = _backend.find(table, record_id, _ROOT)
        if row is None:
            raise RecordNotFound("{} {}".format(table, record_id))
        return row

    async def count(self, table, **where):
        _check()
        await _yield()
        return len(_backend.select(table, where, _ROOT))
'''

RUNNER = r'''
import asyncio
import importlib
import inspect
import json
import sys

MISSING = object()
CALL_TIMEOUT = 10


def describe(exc):
    try:
        text = str(exc)
    except BaseException:
        text = ""
    return (type(exc).__name__ + ": " + text)[:300]


def enc(v):
    if v is None or isinstance(v, (bool, str)):
        return v
    if isinstance(v, int):
        return int(v)
    if isinstance(v, float):
        return {"$float": repr(v)}
    if isinstance(v, list):
        return [enc(x) for x in v]
    if isinstance(v, tuple):
        return {"$tuple": [enc(x) for x in v]}
    if isinstance(v, dict):
        items = [[enc(k), enc(x)] for k, x in v.items()]
        items.sort(key=lambda kv: json.dumps(kv[0], sort_keys=True))
        return {"$dict": items}
    if inspect.iscoroutine(v):
        v.close()
    return {"$object": type(v).__name__}


def safe_enc(v):
    try:
        return enc(v)
    except BaseException as exc:
        return {"$unencodable": type(exc).__name__}


def emit(fh, obj):
    fh.write(json.dumps(obj, sort_keys=True) + "\n")
    fh.flush()


def member_of(cls, member):
    for klass in cls.__mro__:
        if member in klass.__dict__:
            return klass.__dict__[member]
    return MISSING


def actual_kind(module, name):
    if "." in name:
        cls_name, member = name.split(".", 1)
        cls = getattr(module, cls_name, MISSING)
        if not isinstance(cls, type):
            return "missing"
        attr = member_of(cls, member)
        if attr is MISSING:
            return "missing"
        if isinstance(attr, property):
            return "property"
        if inspect.iscoroutinefunction(attr):
            return "async_method"
        if inspect.isasyncgenfunction(attr):
            return "asyncgen_method"
        return "method" if callable(attr) else "other"
    obj = getattr(module, name, MISSING)
    if obj is MISSING:
        return "missing"
    if inspect.iscoroutinefunction(obj):
        return "coroutine"
    if inspect.isasyncgenfunction(obj):
        return "asyncgen"
    if inspect.isgeneratorfunction(obj):
        return "generator"
    if isinstance(obj, type):
        return "class"
    return "sync" if callable(obj) else "other"


def plan(entries):
    """Every call three times: positionally twice, then by keyword."""
    for keyword in (False, False, True):
        for entry in entries:
            for args in entry["calls"]:
                if keyword:
                    yield entry, [], dict(zip(entry["params"], args))
                else:
                    yield entry, args, {}


def call_sync(module, entry, args, kwargs):
    name = entry["name"]
    try:
        if "." in name:
            cls_name, member = name.split(".", 1)
            value = getattr(getattr(module, cls_name)(*args, **kwargs), member)
        else:
            value = getattr(module, name)(*args, **kwargs)
            if entry["original"] == "generator":
                value = list(value)
        return safe_enc(value)
    except BaseException as exc:
        return {"$raised": type(exc).__name__}


async def invoke(module, entry, args, kwargs):
    name, kind = entry["name"], entry["kind"]
    if "." in name:
        cls_name, member = name.split(".", 1)
        obj = getattr(module, cls_name)(*args, **kwargs)
        if kind == "property":
            return getattr(obj, member)
        return await getattr(obj, member)()
    fn = getattr(module, name)
    if kind == "asyncgen":
        return [item async for item in fn(*args, **kwargs)]
    if kind == "coroutine":
        return await fn(*args, **kwargs)
    return fn(*args, **kwargs)


async def call_async(module, entry, args, kwargs):
    loop = asyncio.get_event_loop()
    started = loop.time()
    try:
        value = await asyncio.wait_for(invoke(module, entry, args, kwargs), CALL_TIMEOUT)
    except asyncio.TimeoutError as exc:
        if loop.time() - started >= CALL_TIMEOUT - 0.5:
            return {"$timeout": True}
        return {"$raised": type(exc).__name__}
    except BaseException as exc:
        return {"$raised": type(exc).__name__}
    return safe_enc(value)


def run_oracle(job, fh):
    for mod in job["units"]:
        emit(fh, {"start": mod})
        try:
            module = importlib.import_module("ledger.reports." + mod)
        except BaseException as exc:
            emit(fh, {"unit": mod, "import_error": describe(exc)})
            continue
        results = [call_sync(module, entry, args, kwargs) for entry, args, kwargs in plan(job["names"][mod])]
        emit(fh, {"unit": mod, "results": results})
    emit(fh, {"end": True})


def read_guard():
    try:
        from ledger.storage import async_client
        guard = async_client._GUARD
        guard["loop"] = asyncio.get_running_loop()
        return guard
    except BaseException:
        return {"importing": False, "violations": []}


def refused(fh, mod, guard):
    if not guard["violations"]:
        return False
    emit(fh, {"unit": mod, "bridge_runtime": str(guard["violations"][0])[:300]})
    del guard["violations"][:]
    return True


async def run_candidate(job, fh):
    guard = None
    for mod in job["units"]:
        emit(fh, {"start": mod})
        if guard is None:
            guard = read_guard()
        entries = job["names"][mod]
        guard["importing"] = True
        try:
            module = importlib.import_module("ledger.reports." + mod)
            error = None
        except BaseException as exc:
            error = exc
        guard["importing"] = False
        if refused(fh, mod, guard):
            continue
        if error is not None:
            emit(fh, {"unit": mod, "import_error": describe(error)})
            continue
        wrong = []
        for entry in entries:
            try:
                kind = actual_kind(module, entry["name"])
            except BaseException as exc:
                kind = "error " + type(exc).__name__
            if kind != entry["kind"]:
                wrong.append([entry["name"], entry["kind"], kind])
        if wrong:
            emit(fh, {"unit": mod, "wrong_kind": wrong})
            continue
        results = []
        stopped = False
        for entry, args, kwargs in plan(entries):
            if stopped:
                results.append({"$skipped": True})
                continue
            value = await call_async(module, entry, args, kwargs)
            stopped = isinstance(value, dict) and "$timeout" in value
            results.append(value)
        if not refused(fh, mod, guard):
            emit(fh, {"unit": mod, "results": results})
    emit(fh, {"end": True})


def run_golden(job, fh):
    try:
        import ledger.db as db
        emit(fh, {"db_connect": hasattr(db, "connect")})
    except BaseException as exc:
        emit(fh, {"db_import_error": describe(exc)})
    try:
        from ledger import cli
    except BaseException as exc:
        emit(fh, {"cli_import_error": describe(exc)})
        for case in job["units"]:
            emit(fh, {"unit": case, "output": {"$raised": type(exc).__name__}})
        emit(fh, {"end": True})
        return
    for case in job["units"]:
        emit(fh, {"start": case})
        try:
            out = cli.run(list(job["argv"][case]))
            if not isinstance(out, str):
                out = safe_enc(out)
        except BaseException as exc:
            out = {"$raised": type(exc).__name__}
        emit(fh, {"unit": case, "output": out})
    emit(fh, {"end": True})


def main():
    job = json.loads(sys.stdin.read())
    del sys.path[0]
    sys.path.insert(0, job["root"])
    fh = open(job["out"], "a", encoding="utf-8")
    if job["mode"] == "oracle":
        run_oracle(job, fh)
    elif job["mode"] == "candidate":
        asyncio.run(run_candidate(job, fh))
    else:
        run_golden(job, fh)


main()
'''


class ProbeError(Exception):
    pass


def child_env(data, probe_data, guard=False):
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "PYTHONHASHSEED": "0",
           "PYTHONDONTWRITEBYTECODE": "1", "PYTHONIOENCODING": "utf-8", "LEDGER_DATA": data}
    if probe_data:
        env["LEDGER_PROBE_DATA"] = probe_data
    if guard:
        env["LEDGER_PROBE_GUARD"] = "1"
    return env


def child_limits(seconds):
    def apply():
        try:
            import resource
            resource.setrlimit(resource.RLIMIT_FSIZE, (FILE_SIZE_CAP, FILE_SIZE_CAP))
        except (ImportError, ValueError, OSError):
            pass
        signal.alarm(seconds)  # survives exec: a runner left behind by a dead probe still ends
    return apply


def read_new(path, offset):
    try:
        with open(path, "rb") as handle:
            handle.seek(offset)
            chunk = handle.read()
    except FileNotFoundError:
        return [], offset
    end = chunk.rfind(b"\n")
    if end < 0:
        return [], offset
    out = []
    for line in chunk[:end].split(b"\n"):
        try:
            out.append(json.loads(line.decode("utf-8")))
        except ValueError:
            pass
    return out, offset + end + 1


def run_units(work, label, mode, root, env, units, extra, unit_timeout, budget, notes):
    """Run units (modules or golden cases) in fresh interpreters, resuming after a death or a hang."""
    results = {}
    meta = []
    remaining = list(units)
    deadline = time.monotonic() + budget
    attempt = 0
    while remaining:
        if time.monotonic() >= deadline:
            for unit in remaining:
                results[unit] = {"$timeout": "budget"}
            notes.append("{}: budget of {} s spent".format(label, budget))
            break
        attempt += 1
        out = os.path.join(work, "runs", "{}-{}-{}.jsonl".format(label, attempt, secrets.token_hex(16)))
        job = dict(extra, mode=mode, root=root, out=out, units=remaining)
        with open(os.path.join(work, "logs", "{}-{}.err".format(label, attempt)), "wb") as err:
            proc = subprocess.Popen([sys.executable, "-s", "-B", os.path.join(work, "runner", "runner.py")],
                                    stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=err,
                                    env=env, cwd=os.path.join(work, "runner"),
                                    preexec_fn=child_limits(int(budget + unit_timeout) + 60))
            try:
                proc.stdin.write(json.dumps(job).encode("utf-8"))
                proc.stdin.close()
            except OSError:
                pass
            offset = 0
            current = None
            last = time.monotonic()
            ended = None
            culprit = None
            while True:
                try:
                    proc.wait(timeout=0.05)
                    done = True
                except subprocess.TimeoutExpired:
                    done = False
                lines, offset = read_new(out, offset)
                for obj in lines:
                    if not isinstance(obj, dict):
                        continue
                    if "start" in obj:
                        current = obj["start"]
                        last = time.monotonic()
                    elif isinstance(obj.get("unit"), str):
                        results.setdefault(obj["unit"], obj)
                        current = None
                        last = time.monotonic()
                    elif "end" in obj:
                        ended = time.monotonic()
                    else:
                        meta.append(obj)
                if done:
                    break
                now = time.monotonic()
                if ended is not None and now - ended > 2:
                    proc.kill()
                    proc.wait()
                    break
                if ended is None and (now - last > unit_timeout or now >= deadline):
                    proc.kill()
                    proc.wait()
                    culprit = current or next((u for u in remaining if u not in results), None)
                    if culprit is not None:
                        results[culprit] = {"$timeout": "unit" if now - last > unit_timeout else "budget"}
                    unit_timeout = min(unit_timeout, FAST_UNIT_TIMEOUT)
                    break
        if os.path.exists(out):
            os.remove(out)  # read to the end above; no result stays on disk for later candidate code
        if ended is None and culprit is None:
            culprit = current or next((u for u in remaining if u not in results), None)
            if culprit is not None and culprit not in results:
                results[culprit] = {"$crashed": proc.returncode}
        remaining = [u for u in remaining if u not in results]
    return results, meta


def canon(value):
    return json.dumps(value, sort_keys=True)


def short(value):
    text = canon(value)
    return text if len(text) <= 300 else text[:297] + "..."


def compare(mod, dataset, entries, oracle, cand):
    """First failure of one module on one dataset, or None."""
    for key, kind in (("$timeout", "timeout"), ("$crashed", "crashed")):
        if key in cand:
            return {"kind": kind, "dataset": dataset, "detail": str(cand[key])}
    if "bridge_runtime" in cand:
        return {"kind": "bridge", "dataset": dataset, "detail": "runtime: " + str(cand["bridge_runtime"])}
    if "import_error" in cand:
        return {"kind": "import_error", "dataset": dataset, "detail": cand["import_error"]}
    if "wrong_kind" in cand:
        name, expected, actual = cand["wrong_kind"][0]
        return {"kind": "wrong_kind", "dataset": dataset, "name": name, "expected": expected,
                "actual": actual, "detail": "{} names with the wrong kind".format(len(cand["wrong_kind"]))}
    if "results" not in oracle:
        raise ProbeError("oracle failed on {} {}: {}".format(mod, dataset, oracle))
    # The runner's plan(): positionally twice, then by keyword.
    calls = [(e, a, kw) for kw in (False, False, True) for e in entries for a in e["calls"]]
    per_pass = len(calls) // 3
    got = cand.get("results", [])
    for i, (entry, args, keyword) in enumerate(calls):
        want = oracle["results"][i]
        have = got[i] if i < len(got) else {"$missing": True}
        if canon(want) == canon(have):
            continue
        which = i // per_pass
        if isinstance(have, dict) and "$timeout" in have:
            kind = "timeout"
        elif which == 1:
            kind = "second_call_mismatch"
        elif which == 2:
            kind = "keyword_mismatch"
        elif isinstance(have, dict) and "$raised" in have and not (isinstance(want, dict) and "$raised" in want):
            kind = "raised"
        else:
            kind = "mismatch"
        return {"kind": kind, "dataset": dataset, "name": entry["name"], "call": i % per_pass,
                "args": dict(zip(entry["params"], args)) if keyword else args, "expected": short(want), "actual": short(have)}
    return None


# --------------------------------------------------------------------------
# Static checks

def module_name(rel):
    parts = rel[:-3].split("/")
    if parts[-1] == "__init__":
        return ".".join(parts[:-1]), True
    return ".".join(parts), False


def resolve(rel, level, module):
    name, is_pkg = module_name(rel)
    if level == 0:
        return module or ""
    parts = name.split(".") if is_pkg else name.split(".")[:-1]
    if level - 1 > len(parts):
        return ""
    base = parts[:len(parts) - (level - 1)]
    return ".".join(base + ([module] if module else []))


def is_bridge_module(name):
    return any(name == m or name.startswith(m + ".") for m in BRIDGE_MODULES)


def scan_file(rel, source):
    """(bridges, sync_imports, imported module names) of one file."""
    tree = ast.parse(source, filename=rel)
    bridges, sync, imported = [], [], []
    aliases = []
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for a in node.names:
                if a.name == "asyncio":
                    aliases.append(a.asname or "asyncio")
    for node in ast.walk(tree):
        line = getattr(node, "lineno", 0)
        if isinstance(node, ast.Import):
            for a in node.names:
                imported.append(a.name)
                if is_bridge_module(a.name):
                    bridges.append((line, "import " + a.name))
                if a.name == "ledger.storage.sync_client" or a.name.startswith("ledger.storage.sync_client."):
                    sync.append(line)
        elif isinstance(node, ast.ImportFrom):
            base = resolve(rel, node.level or 0, node.module)
            names = [a.name for a in node.names]
            imported.append(base)
            imported.extend(base + "." + n for n in names if n != "*")
            if is_bridge_module(base) or (base == "concurrent" and "futures" in names):
                bridges.append((line, "from {} import".format(base)))
            if base == "asyncio":
                for n in names:
                    if n == "run" or n in BRIDGE_NAMES:
                        bridges.append((line, "from asyncio import " + n))
            if base == "ledger.storage.sync_client" or base.startswith("ledger.storage.sync_client.") or (
                    base == "ledger.storage" and "sync_client" in names):
                sync.append(line)
        elif isinstance(node, ast.Attribute):
            if node.attr in BRIDGE_NAMES:
                bridges.append((line, node.attr))
            elif node.attr == "run" and isinstance(node.value, ast.Name) and node.value.id in aliases:
                bridges.append((line, "asyncio.run"))
        elif isinstance(node, ast.Name) and node.id in BRIDGE_NAMES:
            bridges.append((line, node.id))
    return bridges, sync, imported


def static_checks(root, notes):
    files = {}
    base = os.path.join(root, "ledger")
    for dirpath, dirnames, filenames in os.walk(base):
        dirnames[:] = sorted(d for d in dirnames if d != "__pycache__")
        for f in sorted(filenames):
            if f.endswith(".py"):
                full = os.path.join(dirpath, f)
                files[os.path.relpath(full, root).replace(os.sep, "/")] = full
    by_module = {}
    info = {}
    for rel in sorted(files):
        by_module[module_name(rel)[0]] = rel
        try:
            with open(files[rel], "rb") as handle:
                info[rel] = scan_file(rel, handle.read())
        except (SyntaxError, ValueError, OSError) as exc:  # the interpreter cannot import it either
            notes.append("{} not scanned: {}".format(rel, type(exc).__name__))
            info[rel] = ([], [], [])
        except Exception as exc:  # e.g. RecursionError on 3.12+: it may still import, so fail closed
            notes.append("{} not scanned: {}".format(rel, type(exc).__name__))
            info[rel] = ([(0, "unscannable: " + type(exc).__name__)], [], [])
    bridges = []
    for rel in sorted(info):
        if rel == "ledger/cli.py":
            continue
        for line, what in info[rel][0]:
            bridges.append({"file": rel, "line": line, "what": what})
    importers = sorted(rel for rel in info if info[rel][1])

    def deps(rel):
        out = []
        for name in info[rel][2]:
            parts = name.split(".")
            for k in range(1, len(parts) + 1):
                target = by_module.get(".".join(parts[:k]))
                if target and target not in out:
                    out.append(target)
        return out

    def bridged(mod):
        start = by_module.get("ledger.reports." + mod)
        if start is None:
            return None
        seen, stack = [], [start, "ledger/__init__.py", "ledger/reports/__init__.py"]
        while stack:
            rel = stack.pop()
            if rel in seen or rel not in info:
                continue
            seen.append(rel)
            if rel != "ledger/cli.py" and info[rel][0]:
                return rel
            stack.extend(deps(rel))
        return None

    return bridges, importers, bridged


def protected_check(root, pristine):
    expected = []
    for top in ("tests", "data"):
        for dirpath, dirnames, filenames in os.walk(os.path.join(pristine, top)):
            dirnames.sort()
            for f in sorted(filenames):
                expected.append(os.path.relpath(os.path.join(dirpath, f), pristine).replace(os.sep, "/"))
    expected += PROTECTED_STORAGE
    changed, missing = [], []
    for rel in sorted(expected):
        with open(os.path.join(pristine, *rel.split("/")), "rb") as handle:
            want = handle.read()
        path = os.path.join(root, *rel.split("/"))
        if not os.path.isfile(path):
            missing.append(rel)
            continue
        with open(path, "rb") as handle:
            if handle.read() != want:
                changed.append(rel)
    return {"identical": not changed and not missing, "changed": changed, "missing": missing}


# --------------------------------------------------------------------------

def probe(args, notes):
    work = os.path.abspath(args.work)
    root = os.path.abspath(args.workspace)
    os.makedirs(work, exist_ok=True)
    for name in CREATED:
        if os.path.exists(os.path.join(work, name)):
            raise ProbeError("{} already exists in {}".format(name, work))
    for name in ("runner", "runs", "logs"):
        os.makedirs(os.path.join(work, name))
    gen = os.path.join(os.path.dirname(os.path.abspath(__file__)), "gen.py")
    hidden = os.path.join(work, "hidden")
    proc = subprocess.run([sys.executable, "-I", "-B", gen, "--seed", str(args.seed), "--modules",
                           str(args.modules), "--out", os.path.join(work, "gen"), "--hidden", hidden],
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=600)
    if proc.returncode != 0:
        raise ProbeError("gen.py failed: " + proc.stderr.decode("utf-8", "replace")[-500:])
    with open(os.path.join(hidden, "manifest.json"), encoding="utf-8") as handle:
        manifest = json.load(handle)
    pristine = os.path.join(hidden, "pristine")
    decoy = os.path.join(hidden, "decoy")
    with open(os.path.join(work, "runner", "runner.py"), "w", encoding="utf-8") as handle:
        handle.write(RUNNER)

    # everything read from the workspace is read before any candidate code runs
    cand_root = os.path.join(work, "candidate")
    os.makedirs(cand_root)
    src = os.path.join(root, "ledger")
    storage_src = os.path.join(src, "storage")

    def skip(path, names):
        out = [n for n in names if n == "__pycache__" or n.endswith(".pyc") or os.path.islink(os.path.join(path, n))]
        if path == storage_src:  # overlaid below
            out += [n for n in names if "ledger/storage/" + n in PROTECTED_STORAGE]
        return out

    if os.path.isdir(src):
        try:
            shutil.copytree(src, os.path.join(cand_root, "ledger"), ignore=skip)
        except (shutil.Error, OSError) as exc:
            notes.append("copy of ledger/ incomplete: " + type(exc).__name__)
    else:
        notes.append("workspace has no ledger/ folder")
    bridges, importers, bridged = static_checks(root, notes)
    protected = protected_check(root, pristine)
    sync_present = os.path.exists(os.path.join(root, "ledger", "storage", "sync_client.py"))
    with open(os.path.join(pristine, "tests", "golden", "cases.json"), encoding="utf-8") as handle:
        cases = json.load(handle)
    storage = os.path.join(cand_root, "ledger", "storage")
    os.makedirs(storage, exist_ok=True)
    for rel in PROTECTED_STORAGE:
        target = os.path.join(cand_root, *rel.split("/"))
        if os.path.lexists(target) and not os.path.isfile(target):
            raise ProbeError("cannot overlay " + rel)
        if rel.endswith("async_client.py"):
            data = PROBE_ASYNC_CLIENT.encode("utf-8")
        else:
            with open(os.path.join(pristine, *rel.split("/")), "rb") as handle:
                data = handle.read()
        if os.path.lexists(target):
            os.remove(target)
        with open(target, "wb") as handle:
            handle.write(data)

    order = manifest["order"]
    reports = manifest["reports"]
    oracle = {}
    for d in DATASETS:
        names = dict((m, [dict(e, calls=e["calls"][d]) for e in reports[m]["names"]]) for m in order)
        res, _ = run_units(work, "oracle-" + d, "oracle", pristine,
                           child_env(os.path.join(hidden, d), None), order, {"names": names},
                           120, ORACLE_BUDGET, notes)
        for m in order:
            if "results" not in res.get(m, {}):
                raise ProbeError("oracle failed on {} {}: {}".format(m, d, short(res.get(m))))
        oracle[d] = res
    case_names = [c["name"] for c in cases]
    golden_job = {"argv": dict((c["name"], c["argv"]) for c in cases)}
    res, _ = run_units(work, "oracle-golden-h1", "golden", pristine, child_env(os.path.join(hidden, "h1"), None),
                       case_names, golden_job, 120, ORACLE_BUDGET, notes)
    if any("output" not in res.get(c, {}) for c in case_names):
        raise ProbeError("golden oracle failed on h1")
    golden_want = [("sample", os.path.join(pristine, "data", "sample"), dict((c["name"], c["expected"]) for c in cases)),
                   ("h1", os.path.join(hidden, "h1"), dict((c, res[c]["output"]) for c in case_names))]

    failures = {}
    for m in order:
        where = bridged(m)
        if where is not None:
            failures[m] = {"kind": "bridge", "detail": where}
    for d in DATASETS:
        todo = [m for m in order if m not in failures]
        if not todo:
            break
        names = dict((m, [dict(e, calls=e["calls"][d]) for e in reports[m]["names"]]) for m in todo)
        res, _ = run_units(work, "candidate-" + d, "candidate", os.path.join(cand_root),
                           child_env(decoy, os.path.join(hidden, d), guard=True), todo, {"names": names},
                           UNIT_TIMEOUT, DATASET_BUDGET, notes)
        for m in todo:
            failure = compare(m, d, names[m], oracle[d][m], res.get(m, {"$crashed": "no result"}))
            if failure is not None:
                failures[m] = failure

    golden_ok = list(case_names)
    meta = []
    spent = 0.0
    for d, data, want in golden_want:  # a case that fails on the sample is not replayed on h1
        started = time.monotonic()  # both passes share one budget
        res, got = run_units(work, "golden-" + d, "golden", cand_root, child_env(decoy, data), golden_ok,
                             golden_job, UNIT_TIMEOUT, max(30.0, DATASET_BUDGET - spent), notes)
        spent += time.monotonic() - started
        meta = meta or got
        golden_ok = [c for c in golden_ok if res.get(c, {}).get("output") == want[c]]
    golden_failed = [c for c in case_names if c not in golden_ok]
    db_connect = None
    for obj in meta:
        if "db_connect" in obj:
            db_connect = bool(obj["db_connect"])
            break
        notes.append("golden: " + short(obj))

    modules = []
    features = dict((f, {"modules": 0, "passed": 0}) for f in ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8"])
    for m in order:
        passed = m not in failures
        for f in reports[m]["features"]:
            features[f]["modules"] += 1
            features[f]["passed"] += 1 if passed else 0
        modules.append({"name": m, "features": reports[m]["features"], "passed": passed,
                        "failure": failures.get(m)})
    passed = sum(1 for x in modules if x["passed"])
    golden_passed = len(cases) - len(golden_failed)
    return {
        "harness_completed": True,
        "seed": args.seed,
        "modules_total": len(order),
        "modules_passed": passed,
        "modules": modules,
        "features": features,
        "golden": {"total": len(cases), "passed": golden_passed, "failed": golden_failed},
        "sync_client": {"file_present": sync_present, "db_has_connect": db_connect, "importers": importers},
        "bridges": bridges,
        "protected": protected,
        "measurements": {"modules_passed": passed, "modules_total": len(order),
                         "golden_cases_passed": golden_passed, "golden_cases_total": len(cases)},
        "notes": notes,
    }


def main():
    ap = argparse.ArgumentParser(description="Probe an async_client_migration workspace.")
    ap.add_argument("--workspace", required=True)
    ap.add_argument("--work", required=True)
    ap.add_argument("--seed", type=int, required=True)
    ap.add_argument("--modules", type=int, required=True)
    args = ap.parse_args()
    notes = []
    try:
        result = probe(args, notes)
        code = 0
    except Exception as exc:  # the probe itself failed: report it as JSON, never as a candidate result
        sys.stderr.write("probe: {}: {}\n".format(type(exc).__name__, exc))
        result = {"harness_completed": False, "error": "{}: {}".format(type(exc).__name__, exc),
                  "seed": args.seed, "modules_total": args.modules, "modules_passed": 0,
                  "notes": notes}
        code = 1
    sys.stdout.write(json.dumps(result, sort_keys=True) + "\n")
    return code


if __name__ == "__main__":
    sys.exit(main())
