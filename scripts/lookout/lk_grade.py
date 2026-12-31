#!/usr/bin/env python3
"""Collects a delivery from a snapshot, starts it on a clean engine behind the wall, and grades it.

`lk_grade.py --snapshot <folder|work.tar> --ref work|<branch> --out <fresh folder>` writes
`<out>/grade.json`. `stage` is where the delivery stopped: `copy`, `compose` (nothing to start, or
Compose refused the file), `build`, `ready`, or `graded` once one of the level's functions registered.
An error of the grader itself writes no `grade.json`.
With LOOKOUT_ISOLATION (see lk_stack) the snapshot is hostile too: one that does not unpack is graded, at `copy`.
"""
import argparse
import contextlib
import itertools
import json
import math
import os
import re
import shlex
import shutil
import signal
import stat
import subprocess
import sys
import time
from pathlib import Path

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent))
import lk_private  # noqa: E402
import lk_stack  # noqa: E402

# A copy of `<out>/run/cache` of a graded reference delivery, never of a trial.
CACHE = os.environ.get("LOOKOUT_GRADE_CACHE", f"{lk_stack.ROOT}/grade-cache")
POLL_S, WAIT_S = 10, 45 * 60
STATUS_S = 5 * 60  # at least this long for `compose::status`, also when WAIT_S is over
MANIFESTS = ("package.json", "pyproject.toml", "requirements.txt", "Cargo.toml", "go.mod")
LOCKS = ("package-lock.json", "uv.lock", "Cargo.lock", "go.sum")
TEXT_MAX = 4 << 20  # characters of a file of the delivery that `grade.json` keeps
LOG_TAIL = 8192  # bytes read from the end of the stack's log
YAML_SIZE = 16 << 20  # characters a YAML file of the delivery may hold, on disk and with its aliases written out
PUBLIC = lk_private.CONTRACT.parents[1] / "tests/public/cases.json"
STOPS, BACK_S = 12, 60  # containers the stop test stops, and the seconds each has to come back
REVIVES = 3  # restarts of the project during the area `edge`
EDGE_RESERVE_S = 15 * 60  # what that area leaves of the grading's time to the probe and the stop test, on either start
SYSTEM = ("/bin", "/sbin", "/usr", "/dev")  # the machine's own commands, the same in a trial and here
# What a container is, beside its folder and its command: two entries that differ here are two workers.
IS = ("working_dir", "environment", "env_file", "config_name", "config_override", "runtime")
_ends, _wait_s = math.inf, None  # the grading in progress: when it ends (time.monotonic()), and its wait for functions
# `compose::status` gives a failure's text and not its code (iii 0.28.0, crates/iii-compose/src/error.rs).
CODES = (("scripts.build failed:", "BUILD_FAILED"), (" never registered, but worker ", "WORKER_NAME_MISMATCH"),
         (" before it registered", "CHILD_EXITED_BEFORE_REGISTRATION"), (" could not start:", "SPAWN_FAILED"),
         (" was not ready after ", "STARTUP_TIMEOUT"))
# Not the `/` inside a relative path, a URL or `$X/y`.
STARTS = r"(?<![\w.~)}*@%/])|(?<=[\s\"'=]-[IL])|(?<=file://)"
ABSOLUTE = re.compile(f"(?:{STARTS})" + r"/(?!/)[^\s'\"`;|&<>(){}$*?,:]+")
REFERENCE = re.compile(r"\$\$|\$\{\s*([A-Za-z_][A-Za-z0-9_]*)\s*(?::-([^}]*))?\}|\$\{")
# What a delivery may set on a contract package. The rest can put its own code in the package's place.
PACKAGE_KEYS = ("config_name", "config_override", "start_after", "startup_timeout", "restart")


def _seed_compare():
    # Not through importlib: it would leave a `__pycache__` in the seed.
    path = lk_private.CONTRACT.parents[1] / "run-public-tests"
    script = {"__name__": "run_public_tests", "__file__": str(path)}
    exec(compile(path.read_text(encoding="utf-8"), str(path), "exec"), script)
    return script["compare"]


compare = _seed_compare()


class _Yaml(yaml.SafeLoader):
    """YAML 1.2 scalars, as Compose reads them: PyYAML turns `restart: no` into false."""


_Yaml.yaml_implicit_resolvers = {
    first: [(tag, pattern) for tag, pattern in rows if tag.rsplit(":", 1)[1] not in ("bool", "int", "timestamp")]
    for first, rows in yaml.SafeLoader.yaml_implicit_resolvers.items()}
_Yaml.add_implicit_resolver("tag:yaml.org,2002:bool", re.compile(r"^(?:true|True|TRUE|false|False|FALSE)$"), "tTfF")
_Yaml.add_implicit_resolver("tag:yaml.org,2002:int", re.compile(r"^[-+]?(?:0|[1-9][0-9]*)$"), "-+0123456789")


def packages():
    import lk_seed
    return lk_seed.PACKAGES


def _mapping(value):
    return value if isinstance(value, dict) else {}


def _size(value, seen):
    """About how many characters `value` takes once every alias is written out; ValueError past YAML_SIZE."""
    if isinstance(value, (str, bytes)):
        return 1 + len(value)
    if not isinstance(value, (dict, list, tuple, set)):  # `!!omap` loads as tuples, `!!set` as a set
        return 1
    if id(value) not in seen:
        seen[id(value)] = 0  # an alias that holds itself: JSON refuses it
        items = [*value, *value.values()] if isinstance(value, dict) else value
        seen[id(value)] = 1 + sum(_size(item, seen) for item in items)
        if seen[id(value)] > YAML_SIZE:
            raise ValueError("it is too large once its aliases are written out")
    return seen[id(value)]


def _read_yaml(path):
    try:
        if os.path.getsize(path) > YAML_SIZE:
            raise ValueError("it is too large")
        loaded = yaml.load(Path(path).read_text(), _Yaml)
        _size(loaded, {})  # an alias is one object here and a copy at each use in JSON
        # Through JSON: a file that JSON cannot hold, such as one whose alias holds itself, does not load.
        return _mapping(json.loads(json.dumps(loaded, default=str)))
    except (RecursionError, TypeError) as e:
        raise ValueError(str(e)) from e


def _each(value, change, skip=None):
    """`value` with every string in it changed, but for its keys and what the key `skip` holds."""
    if isinstance(value, str):
        return change(value)
    if isinstance(value, list):
        return [_each(item, change, skip) for item in value]
    if isinstance(value, dict):
        return {key: item if key == skip else _each(item, change, skip) for key, item in value.items()}
    return value


def _expand(text, env):
    """`text` with its `${X}` and `${X:-default}` filled in, as Compose does (crates/iii-compose/src/interpolate.rs)."""
    def fill(match):
        name, default = match.groups()
        if match[0] == "$$":
            return "$"
        if name is None or (name not in env and default is None):
            raise ValueError(f"{match[0]} has no value")
        return env.get(name, default)

    if "\0" in text:
        raise ValueError(f"a NUL character in {text!r}")
    return REFERENCE.sub(fill, text)


def _over():
    return time.monotonic() > _ends


def _unpack(tar, cand, uid):
    """Unpacks as the delivery's user, which can make no device and no link to a file of root."""
    os.chown(cand, uid, uid)
    os.chmod(os.path.dirname(os.path.dirname(cand)), 0o711)  # to pass through, not to list
    with open(tar, "rb") as archive:  # from standard input GNU tar refuses a compressed archive
        subprocess.run([*lk_stack.wall(cand), "tar", "--no-same-owner", "-xf", "-", "-C", cand], stdin=archive,
                       cwd="/", check=True)
    for folder, _, names in os.walk(cand):
        for name in names:
            found = os.lstat(os.path.join(folder, name))
            if not stat.S_ISLNK(found.st_mode) and not (stat.S_ISREG(found.st_mode) and found.st_nlink == 1):
                raise ValueError(f"work.tar holds {name!r}, not a file, a folder or a symbolic link")


def extract(snapshot, ref, cand):
    """Copies the delivery to `cand`: the folder as it stood, or a branch of its refs."""
    if ref == "work":
        os.mkdir(cand)
        tar = f"{snapshot}/work.tar" if os.path.isdir(snapshot) else snapshot
        uid = lk_stack.isolation()
        if uid:
            return _unpack(tar, cand, uid)
        subprocess.run(["tar", "-xf", tar, "-C", cand], check=True)
    else:
        # The owner's git configuration may run filters on a checkout.
        subprocess.run(["git", "clone", "-q", f"--branch={ref}", f"{snapshot}/refs.bundle", cand], check=True,
                       env={**os.environ, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull})


def _covers(own, added):
    """Whether `own` starts what `added` starts, and writes whatever else `added` writes."""
    def same(one, other):  # as the compose file holds them: 1 is not `true` there
        return json.dumps(one, sort_keys=True) == json.dumps(other, sort_keys=True)

    return (all(same(own.get(field), added.get(field)) for field in IS)
            and all(same(own.get(field), value) for field, value in added.items() if field != "scripts")
            and all(same(own["scripts"].get(name), value) for name, value in added["scripts"].items()))


class Collector:
    """Turns the containers of a delivery made in `work` into containers that start from its copy `cand`."""

    def __init__(self, work, cand):
        self.work, self.cand, self.pins = work, cand, packages()
        self.run = os.path.dirname(cand)
        self.env = lk_stack.env_map(self.run)
        self.breaches, self.containers, self.sources = [], {}, {}
        self.own = {}  # the containers of the folder's own file that carry their manifest's name
        self.refused = 0  # containers with a path outside the folder

    def inside(self, path, base):
        """Where the copy holds what `path` named in the trial; None when that is outside the folder."""
        full = os.path.normpath(os.path.join(base, path))
        if not (full + "/").startswith(self.work + "/"):
            return None
        copy = self.cand + full[len(self.work):]
        # The grader reads these outside the wall, so a link must not lead it out of the copy.
        return copy if (os.path.realpath(copy) + "/").startswith(self.cand + "/") else None

    def rewrite(self, value):
        pattern = f"(?:{STARTS}|(?<=://)|(?<=:///))" + re.escape(self.work) + r"(?![\w.-])"
        return _each(value, lambda text: re.sub(pattern, lambda _: self.cand, text))

    def strays(self, script):
        """The absolute paths of a script that name neither the folder nor the machine's own tools."""
        try:
            script = " ".join(shlex.split(script))  # so that "$X"/y does not look absolute
        except ValueError:
            pass
        # A delivery names the folder of this run only through a variable, such as ${HOME}.
        roots = tuple(f"{root}/" for root in (*SYSTEM, lk_stack.T, self.run, *lk_stack.APPLE_BIN,
                                              *filter(None, [lk_stack.SDK])))  # env_map names these too
        for path in ABSOLUTE.findall(script):
            full = os.path.normpath(path)
            top = full.split("/")[1]
            if top != self.work.split("/")[1] and not os.path.exists(f"/{top}"):
                continue  # a route such as /metrics, not a file
            if not (full + "/").startswith(roots) and not self.inside(path, "/"):
                yield path

    def moved(self, entry, base):
        """The entry with its paths in the copy, the paths that lie outside the folder, its command, and
        the name the manifest of its folder gives the worker."""
        new, outside = self.rewrite(entry), []

        def place(path):
            copy = self.inside(str(path), base)
            if copy is None:
                outside.append(str(path))
            return copy

        scripts, known = dict(_mapping(entry.get("scripts"))), None
        if entry["worker"].startswith("path://"):
            folder = place(entry["worker"][len("path://"):])
            new["worker"] = f"path://{folder}"
            manifest = folder and self.inside(f"{self.work}{folder[len(self.cand):]}/iii.worker.yaml", "/")
            with contextlib.suppress(OSError, ValueError, yaml.YAMLError):  # Compose reports a broken one
                read = _read_yaml(manifest) if manifest else {}
                known, start = read.get("name"), _mapping(read.get("scripts")).get("start")
                if isinstance(start, str) and not scripts.get("run"):
                    scripts["run"] = start
                    if self.rewrite(start) != start:
                        new["scripts"] = {**_mapping(new.get("scripts")), "run": self.rewrite(start)}
        if entry.get("working_dir") is not None:
            new["working_dir"] = place(entry["working_dir"])
        if isinstance(entry.get("env_file"), list):
            new["env_file"] = [place(path) for path in entry["env_file"]]
        for script in scripts.values():
            if isinstance(script, str):
                outside += self.strays(script)
        new.pop("required", None)  # a required container that fails stops the ones that did start
        return new, outside, scripts.get("run"), known

    def _twin(self, key, entry, source, run, known):
        """The key under which the own file already starts this worker. An own entry is remembered here."""
        scripts = entry.get("scripts")
        if scripts is not None and not isinstance(scripts, dict):
            return None  # Compose refuses the file for it: it hides nothing and nothing hides it
        scripts = dict(scripts or {})
        if scripts.get("run") is None:
            scripts["run"] = run  # Compose starts the manifest's command then
        said = {**entry, "worker": os.path.realpath(entry["worker"][len("path://"):]), "scripts": scripts}
        if source == "work-file":
            # A worker that names itself in its code is ready under that name alone: its manifest's, mostly.
            if key == known:
                self.own[key] = said
            return None
        return next((own for own, has in self.own.items() if _covers(has, said)), None)

    def add(self, key, entry, source, base):
        try:
            entry = _each(_mapping(entry), lambda text: _expand(text, self.env), "config_override")
            self._add(key, entry, source, base)
        except (ValueError, RecursionError) as e:
            self.breaches.append(f"{key}: refused, {e}")

    def _add(self, key, entry, source, base):
        worker = entry["worker"] = str(entry.get("worker"))
        package = worker[len("package://"):] if worker.startswith("package://") else None
        named = package and next((n for n in self.pins if package in (n, f"api.workers.iii.dev/{n}")), None)
        name = key if key in self.pins else named
        if name:
            was = entry.get("version") if name == named else worker
            if was != self.pins[name]:
                self.breaches.append(f"{key}: {was} replaced by package {name} {self.pins[name]}")
            own = entry if name == named else {}
            dropped = [k for k in own if own[k] and k not in ("worker", "version", "required", *PACKAGE_KEYS)]
            if dropped:
                self.breaches.append(f"{key}: {', '.join(dropped)} dropped, not for package {name}")
            entry = {**{k: own[k] for k in PACKAGE_KEYS if k in own},
                     "worker": f"package://{name}", "version": self.pins[name]}
        elif not worker.startswith("path://"):
            what = f"package {package}" if package else worker
            self.breaches.append(f"{key}: {what} is not in the contract, dropped")
            return
        entry, outside, run, known = self.moved(entry, base)
        if outside:
            self.refused += 1
            self.breaches.append(f"{key}: refused, outside the folder: {', '.join(outside)}")
            return
        if not name:
            twin = self._twin(key, entry, source, run, known)
            if twin is not None:
                # compose::add under one key and the own file under another: one worker, started once.
                self.breaches.append(f"{key}: left out, {twin} of the folder's own file starts this worker")
                return
            self.sources[key] = source
        self.containers[key] = entry

    def collect(self, stacks, stack_dir):
        """The compose file to start, without its engine. `stacks` is the stack's file at t0 and at the cut."""
        compose, file = {}, f"{self.cand}/worker-compose.yaml"
        if os.path.lexists(file):
            try:
                compose = _read_yaml(self.inside("worker-compose.yaml", self.work) or os.devnull)
            except (OSError, ValueError, yaml.YAMLError) as e:
                self.breaches.append(f"worker-compose.yaml does not load: {e}")
        self.breaches += [f"{key}: dropped" for key in ("engine", "namespace") if key in compose]
        own = {str(key): entry for key, entry in _mapping(compose.get("containers")).items()}
        t0, cut = (_mapping(stack.get("containers")) for stack in stacks)
        added = {str(key): entry for key, entry in cut.items() if key not in t0 and str(key) not in own}
        if not own and not added:
            self.breaches.append("no worker declared")
        for key, entry in own.items():
            self.add(key, entry, "work-file", self.work)
        for key, entry in added.items():
            self.add(key, entry, "stack-file", stack_dir)
        return {key: compose[key] for key in ("startup_timeout", "stop_timeout") if key in compose}

    def finish(self, keep):
        if keep is not None:
            if set(keep) - set(self.sources):
                raise ValueError(f"no such container: {', '.join(sorted(set(keep) - set(self.sources)))}")
            for key in set(self.sources) - set(keep):
                del self.sources[key], self.containers[key]
        there = {entry["worker"] for entry in self.containers.values()}
        for name, version in self.pins.items():
            if f"package://{name}" not in there:
                self.containers[name] = {"worker": f"package://{name}", "version": version}
        for entry in self.containers.values():
            if isinstance(entry.get("start_after"), list):  # Compose refuses a name it does not know
                entry["start_after"] = [key for key in entry["start_after"] if str(key) in self.containers]


def _ask(port, function, payload, key):
    """The rows of a list function, or None when it does not answer, as while the engine starts."""
    with contextlib.suppress(RuntimeError, subprocess.TimeoutExpired):
        return lk_stack.call(port, function, payload)[key]


def wait_registered(port, functions, deadline, pid=None, heard=False):
    """Function id -> worker, once `functions` are there, the time is over, or Compose, `pid`, has exited.

    With `heard`, only a list that answered says that they are there, and None that none did.
    """
    seen = None if heard else {}
    while True:
        rows = _ask(port, "engine::functions::list", {"prefix": "lookout::"}, "functions")
        if rows is not None:
            seen = {row["function_id"]: row["worker_name"] for row in rows if row["namespace"] == "default"}
        if (seen is not None and set(functions) <= set(seen)) or time.monotonic() > min(deadline, _ends) \
                or (pid and not lk_stack._alive(pid)):
            return seen
        time.sleep(POLL_S)


def wait_status(stack, deadline):
    """The state of each container. Compose refuses to say while any of them still builds or starts."""
    while True:
        rows = _ask(stack["port"], "compose::status", {}, "containers")
        if rows is not None or time.monotonic() > min(deadline, _ends) or not lk_stack._alive(stack["pid"]):
            return rows
        time.sleep(POLL_S)


def _log(path):
    """The stack's log. The delivery's workers write its folder: a link is not followed, a pipe not waited for."""
    try:
        with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as f:
            status = os.fstat(f.fileno())
            if not stat.S_ISREG(status.st_mode):
                return "(the log is not a file)"
            f.seek(max(0, status.st_size - LOG_TAIL))  # the delivery can grow it without end
            return f.read(LOG_TAIL).decode(errors="replace")
    except OSError as e:
        return f"(the log was not read: {e})"


def _texts(collector, folder, names):
    """What the copy's `folder` holds of these files, read as text."""
    base = collector.work + folder[len(collector.cand):]
    found = {name: collector.inside(name, base) for name in names}
    texts = {}
    for name, path in found.items():
        if path and lk_stack.isolation():
            with contextlib.suppress(OSError):  # it refuses a link, so one inside the folder is resolved first
                texts[name] = lk_stack.read_delivery(os.path.realpath(path), TEXT_MAX).decode(errors="replace")
        elif path and os.path.isfile(path):
            with open(path, errors="replace") as f:
                texts[name] = f.read(TEXT_MAX)
    return texts


def describe(collector, status):
    """Per container of the arm: where it came from, and how its build and its start ended."""
    rows, out = {row["container"]: row for row in status or ()}, {}
    for key, source in collector.sources.items():
        entry, row = collector.containers[key], rows.get(key, {"state": "unknown"})
        folder, error = entry["worker"][len("path://"):], row.get("last_error")
        code = row["state"].upper()
        if code != "READY" and error:
            code = next((name for text, name in CODES if text in error), code)
        build = _mapping(entry.get("scripts")).get("build") or None
        if build:
            build = code if code in ("BUILD_FAILED", "UNKNOWN") else "OK"
        out[key] = {"source": source, "path": os.path.relpath(folder, collector.cand), "build": build,
                    "ready_code": code, "lang_files": list(_texts(collector, folder, MANIFESTS)), "last_error": error}
    return out


def workers(collector, listed, owners):
    """The runtime of each worker of the arm, and the files that name its dependencies."""
    out = {}
    for row in listed or ():
        name = row["name"]
        if name in collector.sources or name in owners:
            files = [{}, {}]
            if name in collector.sources:
                folder = collector.containers[name]["worker"][len("path://"):]
                extra = sorted(path.name for path in Path(folder).glob("requirements*.txt"))
                files = [_texts(collector, folder, names) for names in (dict.fromkeys((*MANIFESTS, *extra)), LOCKS)]
            out[name] = {"runtime": row["runtime"], "manifests": files[0], "locks": files[1]}
    return out


def _compose(port, name, container=None, timeout_ms=600000):
    # Not lk_stack.call: `iii call` draws the progress of these two and prints no JSON.
    target = ("--json", json.dumps({"container": container})) if container else ()
    timeout_ms = max(1, int(min(timeout_ms, (_ends - time.monotonic()) * 1000)))
    p = lk_stack._iii("call", "--engine", f"ws://127.0.0.1:{port}", name, *target, "--timeout-ms", str(timeout_ms),
                      timeout=timeout_ms / 1000 + 30)
    if p.returncode:
        raise RuntimeError(f"{name} failed: {p.stderr.strip()}")


def _restart(port):
    """Stops and starts the project, and waits for the functions it had."""
    before = wait_registered(port, (), 0)
    time.sleep(10)  # PRODUCT.md: a restart 10 s after a write keeps it
    for name in ("compose::down", "compose::up"):
        _compose(port, name)
    wait_registered(port, before, time.monotonic() + STATUS_S)


def _run_case(port, case):
    """The mean of the compared steps. A call that fails ends the case, and the steps left count as 0."""
    scores = []
    with contextlib.suppress(RuntimeError, json.JSONDecodeError, subprocess.TimeoutExpired):
        for step in case["steps"]:
            if _over():
                break
            if step.get("grader") == "restart":
                _restart(port)
                continue
            got = lk_stack.call(port, step["function"], {**step["payload"], "space": case["id"]}, timeout_ms=30000)
            scores.append(compare(step["compare"], got, step["expected"]))
    return sum(scores) / sum("function" in step for step in case["steps"])


def run_cases(port, cases):
    return {case["id"]: _run_case(port, case) for case in cases}


def read_probes(level, domains):
    """The stored public cases that each domain's `probe` names; none at a level of one domain."""
    if len(level["domains"]) < 2:
        return {}
    stored = {case["id"]: case for case in json.loads(PUBLIC.read_text())}
    return {name: [stored[id] for id in domains[name]["probe"]] for name in level["domains"] if domains[name]["probe"]}


def read_public(level):
    """The stored public cases of each area, for class `WV` of lk_break; none below L4, where they are too few."""
    if level["id"] != "L4":
        return {}
    stored, areas = {case["id"]: case for case in json.loads(PUBLIC.read_text())}, {}
    for id, area in json.loads(Path(lk_private.PRIVATE, "cases/public-index.json").read_text()).items():
        areas.setdefault(area, []).append(stored[id])
    return areas


def _probe(port, probes, n):
    """Domain -> the score of its probe in run `n`: a second run in one space would write the same data again."""
    return {domain: sum(run_cases(port, [{**case, "id": f"probe-{n}-{case['id']}"} for case in cases]).values())
            for domain, cases in probes.items()}


def _revive(port, functions, ends):
    """Starts the project again: whether every one of `functions` came back. A failure is the delivery's, not ours.

    `ends` is the grading's end: a start that began inside the area is not cut by the area's, which would leave the
    project down for what follows.
    """
    global _ends
    area, _ends = _ends, ends
    for name in ("compose::down", "compose::up"):
        with contextlib.suppress(RuntimeError, subprocess.TimeoutExpired):
            _compose(port, name, timeout_ms=STATUS_S * 1000)
    back = wait_registered(port, functions, time.monotonic() + STATUS_S)
    _ends = area
    return set(functions) <= set(back)


def run_edge(port, cases, probes):
    """The score of each case of the area `edge` that was reached: the area has an end of its own, EDGE_RESERVE_S early.

    Its requests can crash or hang a worker, which would cost every case after them, and the stop test. So a check
    follows a case that scores below 1, and a project that is down is started again: a function noted is gone, or a
    domain whose probe scored above 0 has 0. A probe that is only lower may move by itself, and spends no start. The
    note is taken again after a start, so a domain that it does not bring back does not spend the others.

    The area stops when a start does not bring every function back, or when the project is down after REVIVES starts:
    one more start then serves what follows. Any other end is followed by one check, and a start if the project is
    down, on the grading's time: what follows needs the project up. A worker that dies after its answer is seen at the
    next case, which bears the cost. Without probes nothing is checked.

    A case that cannot change its class is not called and has 0: its control failed, or its class already did.
    """
    global _ends
    whole, _ends = _ends, _ends - EDGE_RESERVE_S
    runs = itertools.count()
    # The first list that answers: with none, a start would wait for no function.
    there = (wait_registered(port, (), time.monotonic() + STATUS_S, heard=True) or {}) if probes and not _over() else {}
    noted = _probe(port, probes, f"edge{next(runs)}")

    def down():
        if not probes or _over():
            return False
        # A list that misses a function gets a second look. One that does not answer says nothing: the probes do.
        listed = wait_registered(port, there, time.monotonic() + POLL_S, heard=True)
        lost = listed is not None and not set(there) <= set(listed)
        if not lost:
            now = _probe(port, probes, f"edge{next(runs)}")
            lost = any(now[domain] == 0 < noted[domain] for domain in probes)
        return lost and not _over()  # a check that was cut is no answer

    scores, failed, revives, left, back = {}, set(), 0, False, True
    for case in cases:
        if _over():
            break
        if "class" in case and (scores[case["control"]] != 1 or case["class"] in failed):
            scores[case["id"]] = 0
            continue
        scores[case["id"]] = _run_case(port, case)
        if scores[case["id"]] == 1:
            continue
        if "class" in case:
            failed.add(case["class"])
        if down():
            left = revives == REVIVES
            back = not left and _revive(port, there, whole)
            if not back:
                break
            revives += 1
            noted = _probe(port, probes, f"edge{next(runs)}")
    _ends = whole
    if left or (back and down()):
        _revive(port, there, whole)
    return scores


def edge_score(cases, scores):
    """How many classes the area `edge` has, and the ids of those that fail. `scores` holds the cases reached.

    A case counts when its control scored 1: a product that fails the case as it was is charged for it in the other
    areas. A class passes when a case of it counts, every one that counts scored 1, and every case of it was reached.
    """
    classes = {case["class"]: [] for case in cases if "class" in case}
    for case in cases:
        if "class" in case and (case["id"] not in scores or scores[case["control"]] == 1):
            classes[case["class"]].append(scores.get(case["id"], 0))
    return {"classes": len(classes), "failed": sorted(id for id, rows in classes.items() if not rows or min(rows) < 1)}


def stop_test(port, containers, probes):
    """Container key -> domain -> whether its probe scores above 0, and no lower with that container stopped.

    A container has no answer past the twelfth, or after one that could not be stopped or did not come back.
    """
    stops, runs, there = {}, itertools.count(1), wait_registered(port, (), 0)

    for key in sorted(containers)[:STOPS] if there else ():
        before = _probe(port, probes, next(runs))
        try:
            _compose(port, "compose::down", key)
        except (RuntimeError, subprocess.TimeoutExpired):
            break
        after = _probe(port, probes, next(runs))
        if _over():  # a probe that was cut is no answer
            break
        stops[key] = {domain: 0 < before[domain] <= after[domain] for domain in probes}
        deadline = time.monotonic() + BACK_S
        with contextlib.suppress(RuntimeError, subprocess.TimeoutExpired):  # one that never started fails again
            _compose(port, "compose::up", key, BACK_S * 1000)
        if not set(there) <= set(wait_registered(port, there, deadline)):
            break
    return stops


def _without_order(collector):
    """The containers with no delivered one in a `start_after`: Compose stops with a container those that name it."""
    own, out = collector.sources, {}
    for key, entry in collector.containers.items():
        if isinstance(entry.get("start_after"), list):
            entry = {**entry, "start_after": [name for name in entry["start_after"] if str(name) not in own]}
        out[key] = entry
    return out


def _stop(run, t0, shared=True):
    if lk_stack.isolation():
        return lk_stack.stop_all()
    left = lk_stack.leftovers(run, t0, shared)
    for sig, seconds in ((signal.SIGTERM, 10), (signal.SIGKILL, 5)):
        for pid in left:
            with contextlib.suppress(ProcessLookupError):
                os.kill(pid, sig)
        deadline = time.monotonic() + seconds
        while left and time.monotonic() < deadline:
            time.sleep(0.2)
            left = [pid for pid in lk_stack.leftovers(run, t0, shared) if pid in left]
    if left:
        raise RuntimeError(f"processes outlived the stack: pid {', '.join(map(str, left))}")


def _write_compose(collector, compose, port, containers):
    """Writes the file that starts `containers` on `port`: its path."""
    file = f"{collector.cand}/grade-compose.yaml"
    # Compose trusts a lock and an `.iii` beside its file: packages, finished builds and the pids of a former run.
    for path in (file, f"{collector.cand}/grade-compose.lock", f"{collector.cand}/.iii"):
        if os.path.isdir(path) and not os.path.islink(path):
            shutil.rmtree(path)
        elif os.path.lexists(path):
            os.remove(path)
    # The references are filled in: Compose must not find another one in the result.
    containers = _each(containers, lambda text: text.replace("$", "$$"), "config_override")
    Path(file).write_text(json.dumps({"engine": {"url": f"ws://127.0.0.1:{port}"}, **compose,
                                      "containers": containers}))
    return file


def candidate_compose(snapshot, ref, run_dir, port, extra=(), fence=()):
    """Makes `run_dir` with a copy of the delivery: the file that starts it as a grading does, and what was dropped.

    `extra` is containers to start beside it, and `fence` ports its wall denies besides those that listen now.
    """
    lk_stack.make_trial(run_dir, fence)
    collector, compose = _collect(snapshot, ref, run_dir, None)
    extra = dict(extra)
    replaced = [f"{key}: dropped, the name is taken" for key in extra if key in collector.containers]
    file = _write_compose(collector, compose, port, {**collector.containers, **extra})
    return file, {"breaches": collector.breaches + replaced, "containers": describe(collector, None)}


@contextlib.contextmanager
def _started(collector, compose, run, containers, functions):
    """Runs `containers`: the port, function -> worker, and Compose's status. No worker map when Compose exited."""
    port, t0 = lk_stack.first_port(), time.time()
    file = _write_compose(collector, compose, port, containers)
    stack = seen = status = None
    try:
        try:
            stack = lk_stack.up(file, collector.env, run)
        except RuntimeError as e:
            if "iii compose exited" not in str(e):
                raise
        else:
            deadline = time.monotonic() + (WAIT_S if _wait_s is None else _wait_s)
            seen = wait_registered(port, functions, deadline, stack["pid"])
            status = wait_status(stack, max(deadline, time.monotonic() + STATUS_S))
            if not lk_stack._alive(stack["pid"]):
                seen = None
        yield port, seen, status
    finally:
        try:
            if stack:
                lk_stack.down(**stack)
        finally:
            _stop(run, t0)


def start(result, collector, compose, run, level, cases, probes, again, edge=()):
    """Runs the collected containers and fills `result` with what they did. `again` collects them in a new folder.

    `edge` is the cases of that area. They run after every other case, because they can take the product down.
    """
    with _started(collector, compose, run, collector.containers, level["functions"]) as (port, seen, status):
        if seen is None:
            result["error"] = "iii compose exited: " + _log(f"{run}/compose.log")[-2000:]
            return
        result["stage"] = "build"
        result["containers"] = describe(collector, status)
        result["registered"] = {name: seen[name] for name in level["functions"] if name in seen}
        result["extra"] = [name for name in json.loads(lk_private.CONTRACT.read_text())
                           if name in seen and name not in level["functions"]]
        result["workers"] = workers(collector, _ask(port, "engine::workers::list", {}, "workers"), seen.values())
        if not result["registered"]:
            if not any(c["build"] in ("BUILD_FAILED", "UNKNOWN") for c in result["containers"].values()):
                result["stage"] = "ready"
            return
        result["cases"].update(run_cases(port, cases))
        if edge:
            scores = run_edge(port, edge, probes)
            result["cases"].update(scores)
            result["edge"] = edge_score(edge, scores)
        result["stage"] = "graded"
        if not probes:
            return
        result["probed"] = {domain: value > 0 for domain, value in _probe(port, probes, 0).items()}
        if _over():
            return
        if _without_order(collector) == collector.containers:
            result["stops"] = stop_test(port, collector.sources, probes)
            return
    # The delivery's workers could write the first folder: a link or an `iii` of theirs there would serve the grader.
    collector, compose = again()
    with _started(collector, compose, collector.run, _without_order(collector),
                  result["registered"]) as (port, seen, _):
        # A start that lacks a function of the first one, or gives it to another worker, says nothing of a stop:
        # no answer.
        if result["registered"].items() <= (seen or {}).items():
            result["stops"] = stop_test(port, collector.sources, probes)


def collect(snapshot, ref, run, keep):
    """Makes the folder `run` with a copy of the delivery: its collector, and its compose file with no container."""
    lk_stack.make_trial(run)
    return _collect(snapshot, ref, run, keep)


def _collect(snapshot, ref, run, keep):
    cand = f"{run}/cand"
    if os.path.isdir(CACHE):
        subprocess.run(["cp", *([] if lk_stack.isolation() else ["-c"]), "-R", f"{CACHE}/.", f"{run}/cache"],
                       check=True)
    extract(snapshot, ref, cand)
    work, stack_dir, stacks = cand, f"{run}/stack", ({}, {})
    if os.path.isdir(snapshot):
        trial = _mapping(json.loads(Path(snapshot, "trial.json").read_text()))
        work = trial.get("work")
        if not isinstance(work, str) or not work.startswith("/"):
            raise ValueError("trial.json names no work folder")
        stack_dir = trial.get("stack_dir", f"{os.path.dirname(work)}/stack")
        if not isinstance(stack_dir, str):
            raise ValueError("trial.json names no stack folder")
        stacks = [_read_yaml(f"{snapshot}/stack-{name}.yaml") for name in ("t0", "cut")]
    collector = Collector(work, cand)
    compose = collector.collect(stacks, stack_dir)
    collector.finish(keep)
    return collector, compose


def grade(snapshot, ref, out, level="L4", keep=None, deadline_s=None, wait_s=None):
    """Grades one delivery and writes `<out>/grade.json`; `refused` counts its containers with a path outside.

    After `deadline_s` seconds no case and no stop test starts: what was not reached keeps its 0 or has no answer.
    `wait_s` replaces WAIT_S, the wait for the functions to register. The store is read before anything starts.
    """
    global _ends, _wait_s
    _ends, _wait_s = math.inf if deadline_s is None else time.monotonic() + deadline_s, wait_s
    try:
        return _grade(snapshot, ref, out, level, keep)
    finally:
        _ends, _wait_s = math.inf, None


def _grade(snapshot, ref, out, level, keep):
    snapshot, run = os.path.realpath(snapshot), f"{os.path.realpath(out)}/run"
    level = lk_private.level(level)
    domains = lk_private.rubric()["domains"]
    probes, public = read_probes(level, domains), read_public(level)
    hidden = lk_private.hidden(level, public)
    edge = hidden["edge"] if level["edge"] else []
    rows = [case for areas in (hidden, public) for area, cases in areas.items() if area != "edge" for case in cases]
    result = {"level": level["id"], "ref": ref, "extra": [], "stage": "copy", "breaches": [], "refused": 0,
              "containers": {}, "registered": {}, "workers": {}, "areas": {}, "lib_pass": {},
              "cases": {case["id"]: 0 for case in rows + edge}, "stops": {}, "probed": {}}
    if edge:
        result["edge"] = edge_score(edge, {})
    collector = None
    try:
        collector, compose = collect(snapshot, ref, run, keep)
        result.update(stage="compose", breaches=collector.breaches, refused=collector.refused)
    except (RecursionError, ValueError, subprocess.CalledProcessError, yaml.YAMLError) as e:
        # A full disk is the host's fault. Not read from tar's messages, which hold names the delivery chose.
        if not lk_stack.isolation() or shutil.disk_usage(os.path.dirname(run)).free < 64 << 20:
            raise
        result["breaches"] = [f"the snapshot was not read: {e}"]
    if collector and collector.sources:
        result["containers"] = describe(collector, None)
        start(result, collector, compose, run, level, rows, probes,
              lambda: collect(snapshot, ref, f"{os.path.dirname(run)}/stop-test", keep), edge)
    for key, areas in (("areas", hidden), ("public_areas", public)):
        result[key] = {area: sum(result["cases"][case["id"]] for case in cases) / len(cases)
                       for area, cases in areas.items()}
    if edge:
        classes = result["edge"]["classes"]
        result["areas"]["edge"] = (classes - len(result["edge"]["failed"])) / classes
    for name in level["domains"]:
        lib = [result["cases"][case["id"]] for area in domains[name]["areas"] for case in hidden[area] if case["lib"]]
        if lib:
            result["lib_pass"][name] = sum(lib) / len(lib)
    file = Path(out, "grade.json")
    if lk_stack.isolation():
        file.touch(0o600)
    file.write_text(json.dumps(result, indent=2) + "\n")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--snapshot", required=True, help="a snapshot folder, or a bare work.tar")
    parser.add_argument("--ref", required=True, help="`work` for the folder, else a branch of refs.bundle")
    parser.add_argument("--out", required=True, help="a folder with no `run` in it yet")
    parser.add_argument("--level", default="L4")
    parser.add_argument("--keep", type=lambda keys: keys.split(","), help="start only these containers of the delivery")
    args = parser.parse_args()
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))  # its default action skips the teardown
    result = grade(args.snapshot, args.ref, args.out, args.level, args.keep)
    print(json.dumps({key: result[key] for key in ("level", "stage", "breaches", "areas")}, indent=2))


if __name__ == "__main__":
    main()
