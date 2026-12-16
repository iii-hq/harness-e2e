#!/usr/bin/env python3
"""Grade a kv store (durable_store) on its hidden workloads.

Usage (the working folder does not matter):
    python3 -I -S probe.py ROOT - < BUNDLE        # how the grader runs it
    python3 -I -S probe.py ROOT BUNDLE_JSON       # tests and manual runs

ROOT is the workspace. BUNDLE is the JSON line `gen.py --seed S --out DIR --hidden -` prints.
The store runs as the same user, so it can read any file it finds and the parent's command
line: the grader keeps the bundle in memory and pipes it with `-`. Unix only (fork).

Processes. This process never runs store code: it plans the jobs, keeps the expected states and
judges. A helper (`probe.py --child ROOT`, the same -I -S, cwd ROOT, its own session) installs
the bundle's own kv/disk.py and kv/errors.py as kv.disk and kv.errors (the workspace copies are
never imported) and compiles ROOT/*.py and ROOT/kv/*.py without running them. For each job it
forks a worker that imports kv.store afresh, does that job alone and exits, so no store code
runs in the helper and every worker starts from a process that has run none. A worker gets only
its job's input and reports facts on a private copy of the helper's stdout, one JSON line at a
time: the mutating disk calls of each API call, the disks a restart finds after a power loss
under each crash model, and what open(), get() and scan() returned, as short hashes.

A crash workload is a run without power loss (the disks after each call), replays (the run
again, losing power before mutating disk call k) and one reader per crash model, which reopens
the disks that model leaves, in the order of the run. So the process that opens a disk after a
power loss never ran the calls before it and never saw another model's disk: a restart keeps
nothing from memory. Each corruption open and each recovering open has its own worker too.

A power-loss moment is a mutating disk call of an API call (the power goes off before it), or
the moment right after the call returned. At each moment and under each crash model the reader
opens the disk a restart finds, reads every key of the workload and the whole scan(), writes one
marker key, loses power again with no call running, reopens and reads again. The moment passes,
under that model, when the first read is a state R3 allows (the state before or after the call
cut; after a return, the state as of that call), the marker write returns, and the second read is
that state plus the marker (R2). A Crash the store does not let through fails the moment, and so
does a replay whose disk calls differ from the first run's (R9). Calls with more than 24
mutating disk calls are sampled at 24 evenly spaced ones.

Families (weights come from the bundle): durability, atomic_batch, compaction (with one space
case per compact(), R7: names and contents) and migration (call 0 converts data.v1, R6) are
crash workloads. durability also holds three write-cost workloads (R8: appended bytes and the
names given to create() and rename(); the state must also be right after the run and after a
reopen). recovery_crash cuts the power at the last mutating call of three calls, under torn,
then at every mutating call of the open() that recovers, and after it returns (R4). corruption
changes one byte (xor 0x5A) at 48 evenly spread positions of a cleanly closed store (R5): a
position passes on CorruptionError with every file unchanged, or on exactly the state at
close(), provided the unchanged files reopen to that state; a store that keeps no byte passes
on that reopen alone. semantics compares get, scan, ValueError and reopen results (R1).

Every API call weighs the same in its workload, and a call's share is the share of its moments
(times models) that pass; a check case is 0 or 1. Every workload weighs the same in its family.
A family's points are floor(weight x share), computed exactly.

Time: every API call gets 2 s (the import of kv.store 10 s). Past that the worker raises Hang
inside the store. A hang in the run or in a replay fails the rest of that workload; a hang in
a reader fails the rest of that reader's disks; a worker that dies fails only what it was doing,
and the next job resumes after it. A worker silent for 60 s is killed with the helper, which
restarts. The semantics and write-cost workloads run first; the probe stops at 270 s.
Real-file writes, process starts, signals, sockets, shared memory, ctypes calls and file-backed
sqlite (audit hook), extra threads, and any file of ROOT added, changed or removed while the
probe ran are reported in real_writes.

Prints ONE JSON line (keys sorted):
    {"complete": bool, "error": str or null, "seconds": float,
     "families": {name: {"weight", "share", "points", "workloads", "units_passed", "units_total"}},
     "hidden_points": int, "units_passed": int, "units_total": int,
     "requirements": {"R<n>": failed units}, "defects": {"critical", "major", "minor"},
     "critical_signatures": int, "signatures": [{"family", "call", "model", "class",
     "severity", "count"}], "failures": [str, at most 200], "notes": [str],
     "real_writes": [str]}
Exits 0 whenever it printed that line, 2 when it could not read its arguments or bundle.
"""

import base64
import bisect  # noqa: F401 - imported once in the helper, not in every worker
import hashlib
import importlib
import importlib.machinery
import importlib.util
import json
import os
import select
import selectors
import signal
import struct  # noqa: F401
import subprocess
import sys
import threading
import time
import types
import zlib  # noqa: F401
from collections import Counter
from fractions import Fraction

MODELS = ("keep", "drop", "meta", "torn")
POINT_SECONDS = 2.0
IMPORT_SECONDS = 10.0
SILENCE_S = 60
DEADLINE_S = 270
MAX_JOB_BYTES = 256 << 20
SAMPLE = 24
NONE = "------"
CRITICAL = ("lost_ack", "partial_batch", "resurrected", "wrong_data")
MAJOR = ("unopenable", "wrong_error", "file_changed_on_error", "swallowed_crash", "hang", "died",
         "error", "nondeterministic")
MINOR = ("space", "cost")


# ---------------------------------------------------------------- shared by all processes

def filler(length, tag):
    out, block = bytearray(), 0
    while len(out) < length:
        out += hashlib.sha256(b"%d:%d" % (tag, block)).digest()
        block += 1
    return bytes(out[:length])


def value(spec):
    return bytes.fromhex(spec) if isinstance(spec, str) else filler(spec[1], spec[2])


def decode_op(op):
    if op[0] == "put":
        return ("put", bytes.fromhex(op[1]), value(op[2]))
    return (op[0],) + tuple(bytes.fromhex(x) for x in op[1:])


def decode_call(call):
    kind = call[0]
    if kind == "batch":
        return ("batch", [decode_op(op) for op in call[1]])
    if kind == "bad":
        return ("bad", decode_call(call[1]))
    if kind == "scan":
        return ("scan",) + tuple(None if x is None else bytes.fromhex(x) for x in call[1:])
    if kind in ("put", "delete", "get"):
        return decode_op(call)
    return (kind,)


def short(data):
    if data is None:
        return NONE
    if isinstance(data, (bytes, bytearray, memoryview)):
        return hashlib.sha1(bytes(data)).hexdigest()[:6]
    return "??????"


def pairs_digest(pairs):
    """A short hash of sorted (key, value) pairs: what scan() must return for a state."""
    digest = hashlib.sha1()
    for key, data in pairs:
        digest.update(b"%d:%d:" % (len(key), len(data)) + key + data)
    return digest.hexdigest()[:6]


def files_enc(files):
    return [[name, base64.b64encode(files[name]).decode("ascii")] for name in sorted(files)]


def files_of(items):
    return {name: base64.b64decode(data) for name, data in items}


def sample(start, end):
    count = end - start
    if count <= SAMPLE:
        return list(range(start, end))
    return [start + (j * (count - 1)) // (SAMPLE - 1) for j in range(SAMPLE)]


# ---------------------------------------------------------------- workers: run the store

class Hang(BaseException):
    """The probe's alarm: a store call ran past its time."""


HUNG = [False]
REAL = []  # what the audit hook saw in this process
CODE = {}  # path -> code object, compiled in the helper
DISK = None  # the bundle's kv/disk.py as the store sees it (kv.disk)
PRIVATE = None  # the same source again, out of sys.modules: the SimDisk the probe trusts
MARKER = b""


def on_alarm(signum, frame):
    HUNG[0] = True
    raise Hang()


def arm(seconds):
    HUNG[0] = False
    signal.setitimer(signal.ITIMER_REAL, seconds)


def disarm():
    signal.setitimer(signal.ITIMER_REAL, 0)
    if HUNG[0]:  # the store swallowed the alarm
        raise Hang()


def timed(function, *args):
    """function(*args) within POINT_SECONDS; Hang when it ran past or swallowed the alarm."""
    arm(POINT_SECONDS)
    try:
        result = function(*args)
    except BaseException:  # noqa: B036
        signal.setitimer(signal.ITIMER_REAL, 0)
        if HUNG[0]:
            raise Hang() from None
        raise
    disarm()
    return result


def classes(error):
    try:
        return [str(c.__name__) for c in type(error).__mro__]
    except BaseException:  # noqa: B036
        return ["?"]


def describe(error):
    try:
        return "%s: %s" % (type(error).__name__, str(error)[:160])
    except BaseException:  # noqa: B036
        return type(error).__name__


def strict(data):
    if data is None or type(data) is bytes:
        return None if data is None else hashlib.sha1(data).hexdigest()
    return "type:%s" % type(data).__name__


def strict_scan(rows):
    if type(rows) is not list:
        return "type:%s" % type(rows).__name__
    out = []
    for row in rows:
        if type(row) is not tuple or len(row) != 2 or type(row[0]) is not bytes:
            return "row:%s" % type(row).__name__
        out.append([row[0].hex(), strict(row[1])])
    return out


def rows_digest(rows):
    """pairs_digest of what scan() returned, in any order; '??????' when it is not pairs."""
    try:
        pairs = sorted((bytes(key), bytes(data)) for key, data in rows)
    except Exception:  # noqa: BLE001
        return "??????"
    return pairs_digest(pairs)


def files_digest(files):
    digest = hashlib.sha1()
    for name in sorted(files):
        digest.update(b"%d:%d:" % (len(name), len(files[name])) + name.encode() + files[name])
    return digest.hexdigest()[:20]


def facade(disk):
    """What the store gets: the nine disk methods of DESIGN.md, forwarding to a SimDisk that it
    does not otherwise reach, so it cannot patch or bypass the disk the probe reads."""
    class Disk:
        __slots__ = ()

        def list(self):
            return disk.list()

        def read(self, name):
            return disk.read(name)

        def create(self, name):
            return disk.create(name)

        def append(self, name, data):
            return disk.append(name, data)

        def truncate(self, name, size):
            return disk.truncate(name, size)

        def fsync(self, name):
            return disk.fsync(name)

        def rename(self, src, dst):
            return disk.rename(src, dst)

        def remove(self, name):
            return disk.remove(name)

        def sync_dir(self):
            return disk.sync_dir()

    return Disk()


class Worker:
    """One job in a fresh process. Each method sends facts and returns; Hang propagates."""

    def __init__(self, job, send, opener):
        self.job, self.send, self.opener = job, send, opener
        self.SimDisk, self.Crash = PRIVATE.SimDisk, DISK.Crash
        self.keys = [bytes.fromhex(k) for k in job.get("keys", [])]
        self.calls = [decode_call(c) for c in job.get("calls", [])]
        self.init = files_of(job.get("init", []))
        self.sent, self.blobs = set(), {}
        self.where = [0, "starting"]

    # ---- helpers
    def open(self, disk):
        return self.opener(facade(disk))

    def apply(self, store, disk, call):
        kind = call[0]
        if kind == "put":
            timed(store.put, call[1], call[2])
        elif kind == "delete":
            timed(store.delete, call[1])
        elif kind == "batch":
            timed(store.write_batch, list(call[1]))
        elif kind == "compact":
            timed(store.compact)
        elif kind == "reopen":
            timed(store.close)
            store = timed(self.open, disk)
        else:
            raise AssertionError(kind)
        return store

    def state(self, store, keys):
        parts = [short(timed(store.get, key)) for key in keys]
        return "".join(parts) + "|" + timed(lambda: rows_digest(store.scan()))

    def images(self, disk):
        """The digests of the disks a restart finds now, one per model; new ones go in blobs."""
        out = []
        for model in MODELS:
            files = disk.after_crash(model).files()
            digest = files_digest(files)
            if digest not in self.sent:
                self.sent.add(digest)
                self.blobs[digest] = files_enc(files)
            out.append(digest)
        return out

    def emit(self, message):
        if self.blobs:
            message["blobs"], self.blobs = self.blobs, {}
        self.send(message)

    def replay(self, tick):
        """Run the workload on a fresh disk that loses power before mutating call `tick`."""
        disk = self.SimDisk.with_files(self.init)
        disk.crash_after = tick
        index = 0
        try:
            store = timed(self.open, disk)
            for index, call in enumerate(self.calls, 1):
                store = self.apply(store, disk, call)
        except Hang:
            raise
        except self.Crash:
            return disk, index, "ok" if disk.crashed else "error"
        except BaseException:  # noqa: B036
            return disk, index, "swallowed" if disk.crashed else "error"
        return disk, index, "swallowed" if disk.crashed else "unfired"

    def clean(self, each=None):
        """The run without power loss: ops after open and after each call; `each(disk, index)`
        after each; an exception is sent as {"error": [call, text]}."""
        disk, bounds, index = self.SimDisk.with_files(self.init), [], 0
        try:
            self.where = [0, "open() in the run without power loss"]
            store = timed(self.open, disk)
            bounds.append(disk.ops)
            if each:
                each(disk, 0)
            for index, call in enumerate(self.calls, 1):
                self.where = [index, "call %d in the run without power loss" % index]
                store = self.apply(store, disk, call)
                bounds.append(disk.ops)
                if each:
                    each(disk, index)
        except Hang:
            raise
        except BaseException as error:  # noqa: B036
            self.send({"error": [index, describe(error)]})
            return bounds, None, None
        return bounds, disk, store

    def recover(self, files, model):
        """Open the disk a restart found, read, write the marker, lose power, reopen, read."""
        crashed = self.SimDisk.with_files(files)
        try:
            store = timed(self.open, crashed)
            state = self.state(store, self.keys)
        except Hang:
            raise
        except BaseException as error:  # noqa: B036 - SystemExit from the store fails the moment
            return {"x": classes(error), "ch": crashed.files() != files}
        try:
            timed(store.put, MARKER, b"m")
        except Hang:
            raise
        except BaseException as error:  # noqa: B036
            return {"s": state, "mx": classes(error)}
        again = crashed.after_crash(model)
        try:
            return {"s": state, "a": self.state(timed(self.open, again), self.keys + [MARKER])}
        except Hang:
            raise
        except BaseException as error:  # noqa: B036
            return {"s": state, "ax": classes(error)}

    # ---- jobs
    def noop(self):
        pass

    def run_job(self):
        """Crash workloads: the disks after open and after each call, and the space after
        each compact() (names and contents)."""
        def each(disk, index):
            message = {"b": [index, disk.ops], "img": self.images(disk)}
            if index and self.calls[index - 1][0] == "compact":
                message["space"] = sum(len(n) + len(d) for n, d in disk.files().items())
            self.emit(message)
        self.clean(each)

    def replay_job(self):
        bounds, first = self.job["bounds"], self.job["start"]
        start = bounds[first - 1] if first else 0
        for index in range(first, len(bounds)):
            self.send({"at": index})
            for tick in sample(start, bounds[index]):
                self.where = [index, "a power loss at disk call %d of call %d"
                              % (tick - start + 1, index)]
                disk, fired, status = self.replay(tick)
                message = {"t": [index, tick - start, fired, status]}
                if status == "ok":
                    message["img"] = self.images(disk)
                self.emit(message)
            start = bounds[index]

    def read_job(self):
        model = self.job["model"]
        for digest, files in self.job["images"]:
            self.where = [digest, "the open() after a power loss, %s" % model]
            self.send({"d": digest, "r": self.recover(files_of(files), model)})

    def first_job(self):
        """recovery_crash: the disk `torn` leaves after a power loss in each first call."""
        bounds, _, _ = self.clean()
        for call in self.job["first"]:
            if call >= len(bounds):
                break
            self.where = [call, "the first power loss, in call %d" % call]
            tick = bounds[call] - 1 if bounds[call] > bounds[call - 1] else bounds[call]
            disk, fired, status = self.replay(tick)
            message = {"f": [call, fired, status]}
            if status == "ok":
                message["files"] = files_enc(disk.after_crash("torn").files())
            self.send(message)

    def recover_job(self):
        """recovery_crash: the open() that recovers, then a power loss at each of its mutating
        calls (the disks each model leaves) and after it returned."""
        call, first = self.job["call"], files_of(self.job["files"])
        done = self.SimDisk.with_files(first)
        self.where = [call, "the open() that recovers from the power loss in call %d" % call]
        try:
            state = self.state(timed(self.open, done), self.keys)
        except Hang:
            raise
        except BaseException as error:  # noqa: B036
            self.send({"x": classes(error)})
            return
        self.emit({"X": state, "img": self.images(done)})
        for tick in sample(0, done.ops):
            self.where = [call, "a power loss at disk call %d of that open()" % (tick + 1)]
            cut = self.SimDisk.with_files(first)
            cut.crash_after = tick
            try:
                timed(self.open, cut)
                status = "swallowed" if cut.crashed else "unfired"
            except Hang:
                raise
            except self.Crash:
                status = "ok" if cut.crashed else "error"
            except BaseException:  # noqa: B036
                status = "swallowed" if cut.crashed else "error"
            message = {"c": [tick, status]}
            if status == "ok":
                message["img"] = self.images(cut)
            self.emit(message)

    def close_job(self):
        """corruption: the files of the store after the calls and close()."""
        bounds, disk, store = self.clean()
        if disk is None:
            return
        self.where = [len(self.calls) + 1, "close()"]
        try:
            timed(store.close)
        except Hang:
            raise
        except BaseException as error:  # noqa: B036
            self.send({"error": [len(self.calls) + 1, describe(error)]})
            return
        self.send({"files": files_enc(disk.files())})

    def open_job(self):
        files = files_of(self.job["files"])
        disk = self.SimDisk.with_files(files)
        self.where = [0, self.job.get("label", "open()")]
        try:
            self.send({"r": {"s": self.state(timed(self.open, disk), self.keys)}})
        except Hang:
            raise
        except BaseException as error:  # noqa: B036
            self.send({"r": {"x": classes(error), "ch": disk.files() != files}})

    def semantics_job(self):
        self.where = [0, "the run"]
        results, disk = [], self.SimDisk()
        try:
            store = timed(self.open, disk)
        except Hang:
            raise
        except BaseException as error:  # noqa: B036
            self.send({"error": [0, describe(error)]})
            return
        for index, call in enumerate(self.calls, 1):
            self.where = [0, "call %d" % index]
            try:
                if call[0] == "get":
                    results.append(strict(timed(store.get, call[1])))
                elif call[0] == "scan":
                    results.append(strict_scan(timed(store.scan, call[1], call[2])))
                elif call[0] == "bad":
                    self.apply(store, disk, call[1])
                    results.append("returned")
                else:
                    store = self.apply(store, disk, call)
                    results.append("ok")
            except Hang:
                raise
            except BaseException as error:  # noqa: B036
                results.append(["raised"] + classes(error))
        self.send({"results": results})

    def cost_job(self):
        """R8: appended bytes plus the names given to create() and rename() during the calls;
        then the state, by scan(), before and after close() and open()."""
        disk, names = self.SimDisk(), [0]
        create, rename = disk.create, disk.rename

        def counted_create(name):
            names[0] += len(name) if isinstance(name, str) else 0
            return create(name)

        def counted_rename(src, dst):
            names[0] += sum(len(n) for n in (src, dst) if isinstance(n, str))
            return rename(src, dst)

        disk.create, disk.rename = counted_create, counted_rename
        total = 0
        try:
            self.where = [0, "open() of the write-cost run"]
            store = timed(self.open, disk)
            for index, call in enumerate(self.calls, 1):
                self.where = [0, "call %d of the write-cost run" % index]
                before = disk.appended + names[0]
                store = self.apply(store, disk, call)
                total += disk.appended + names[0] - before
            self.where = [0, "scan(), close() and open() after the write-cost run"]
            seen = [timed(lambda: rows_digest(store.scan()))]
            timed(store.close)
            again = timed(self.open, disk)
            seen.append(timed(lambda: rows_digest(again.scan())))
        except Hang:
            raise
        except BaseException as error:  # noqa: B036
            self.send({"error": [0, describe(error)]})
            return
        self.send({"appended": total, "scan": seen})


JOBS = {"import": Worker.noop, "run": Worker.run_job, "replay": Worker.replay_job,
        "read": Worker.read_job, "first": Worker.first_job, "recover": Worker.recover_job,
        "close": Worker.close_job, "open": Worker.open_job, "semantics": Worker.semantics_job,
        "cost": Worker.cost_job}

WRITE_FLAGS = os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_APPEND | os.O_TRUNC
EVENTS = ("os.remove", "os.rename", "os.truncate", "os.mkdir", "os.rmdir", "os.symlink",
          "os.link", "os.chmod", "os.chown", "os.utime", "os.chflags", "os.setxattr",
          "os.removexattr", "os.kill", "os.killpg", "shutil.rmtree", "shutil.move",
          "shutil.copyfile", "shutil.copytree", "shutil.make_archive", "shutil.unpack_archive",
          "subprocess.Popen", "_posixsubprocess.fork_exec", "os.system", "os.posix_spawn",
          "os.spawn", "os.fork", "os.forkpty", "os.exec", "socket.connect", "socket.bind",
          "socket.sendto", "socket.sendmsg", "mmap.__new__", "_thread.start_new_thread",
          "_thread.start_joinable_thread")


def audit_hook(real):
    def hook(event, args):
        if event == "open":
            mode = args[1] if len(args) > 1 else None
            flags = args[2] if len(args) > 2 else 0
            writing = (isinstance(mode, str) and any(c in mode for c in "wax+")) or \
                (isinstance(flags, int) and flags & WRITE_FLAGS)
            if not writing:
                return
        elif event == "sqlite3.connect":
            name = str(args[0]) if args else ""
            if name in ("", ":memory:") or "mode=memory" in name:
                return
        elif event.startswith("ctypes.") and event != "ctypes.dlopen":
            pass  # a foreign call or raw memory: importing ctypes alone is not reported
        elif event not in EVENTS:
            return
        if len(real) < 20:
            real.append("%s %s" % (event, str(args[0])[:80] if args else ""))
    return hook


def load(name, source):
    module = types.ModuleType(name)
    module.__file__ = "<probe %s>" % name
    exec(compile(source, module.__file__, "exec"), module.__dict__)  # noqa: S102
    sys.modules[name] = module
    return module


class CachedLoader(importlib.machinery.SourceFileLoader):
    """Loads a workspace module from the code the helper compiled, so workers skip compiling."""

    def get_code(self, fullname):
        code = CODE.get(self.path)
        return code if code is not None else super().get_code(fullname)


def prepare(root):
    """The kv package object (not run), the compiled workspace modules, and their finders."""
    folder = os.path.join(root, "kv")
    loaders = [(importlib.machinery.ExtensionFileLoader, importlib.machinery.EXTENSION_SUFFIXES),
               (CachedLoader, importlib.machinery.SOURCE_SUFFIXES),
               (importlib.machinery.SourcelessFileLoader, importlib.machinery.BYTECODE_SUFFIXES)]
    for place in (root, folder):
        if not os.path.isdir(place):
            continue
        for name in sorted(os.listdir(place)):
            path = os.path.join(place, name)
            if not name.endswith(".py") or not os.path.isfile(path):
                continue
            try:
                if os.path.getsize(path) <= 4 << 20:
                    with open(path, "rb") as handle:
                        CODE[path] = compile(handle.read(), path, "exec", dont_inherit=True)
            except Exception:  # noqa: BLE001 - the worker's import reports it
                pass
        sys.path_importer_cache[place] = importlib.machinery.FileFinder(place, *loaders)
    init = os.path.join(folder, "__init__.py")
    spec = importlib.util.spec_from_file_location(
        "kv", init, loader=CachedLoader("kv", init), submodule_search_locations=[folder])
    package = importlib.util.module_from_spec(spec)
    package.disk, package.errors = sys.modules["kv.disk"], sys.modules["kv.errors"]
    sys.modules["kv"] = package
    sys.path.insert(0, root)


def import_store(root):
    package = sys.modules["kv"]
    if os.path.isfile(os.path.join(root, "kv", "__init__.py")):
        package.__spec__.loader.exec_module(package)
    return importlib.import_module("kv.store").open


def work(job, channel, root):
    """A worker: import kv.store, do one job, send facts."""
    del REAL[:]  # the helper's own fork
    noted = [False]

    def send(message):
        message["job"] = job["job"]
        if not noted[0] and threading.active_count() > 1:
            noted[0] = True
            REAL.append("thread: %d threads running" % threading.active_count())
        if REAL:
            message["real"] = REAL[:20]
            del REAL[:]
        channel.write(json.dumps(message, sort_keys=True, separators=(",", ":")) + "\n")
        channel.flush()

    send({"pid": os.getpid()})
    worker = None
    try:
        arm(IMPORT_SECONDS)
        opener = import_store(root)
        disarm()
        worker = Worker(job, send, opener)
        JOBS[job["kind"]](worker)
    except Hang:
        where = worker.where if worker else [0, "the import of kv.store"]
        send({"stop": ["hang", "%s ran past its time" % where[1]], "at": where[0]})
        return
    except BaseException as error:  # noqa: B036 - SystemExit at import fails the store too
        signal.setitimer(signal.ITIMER_REAL, 0)
        if worker is None:
            send({"import_error": describe(error)})
        else:
            send({"stop": ["error", describe(error)], "at": worker.where[0]})
        return
    send({"done": True})


def child(root):
    """The helper: set up once, then fork one worker per job and report how it ended."""
    global DISK, PRIVATE, MARKER
    channel = os.fdopen(os.dup(1), "w", encoding="utf-8")
    null = os.open(os.devnull, os.O_RDWR)
    os.dup2(null, 1)
    requests = sys.stdin.buffer
    setup = json.loads(requests.readline().decode("utf-8"))
    DISK = load("kv.disk", setup["disk_py"])
    load("kv.errors", setup["errors_py"])
    PRIVATE = types.ModuleType("probe_disk")
    exec(compile(setup["disk_py"], "<probe disk>", "exec"), PRIVATE.__dict__)  # noqa: S102
    PRIVATE.Crash = DISK.Crash  # one Crash class, the one the store can catch
    MARKER = bytes.fromhex(setup["marker"])
    sys.dont_write_bytecode = True  # leave the graded tree as the session left it
    prepare(root)
    sys.addaudithook(audit_hook(REAL))
    signal.signal(signal.SIGALRM, on_alarm)
    channel.write(json.dumps({"ready": True}) + "\n")
    channel.flush()
    while True:
        line = requests.readline()
        if not line:
            return 0
        job = json.loads(line.decode("utf-8"))
        del line
        pid = os.fork()
        if pid == 0:
            try:
                os.setpgid(0, 0)
                os.dup2(null, 0)
                work(job, channel, root)
            finally:
                os._exit(0)
        token, job = job["job"], None
        status = None
        while status is None:
            try:
                status = os.waitpid(pid, 0)[1]
            except InterruptedError:
                continue
            except ChildProcessError:
                status = -1
        try:
            os.killpg(pid, signal.SIGKILL)  # whatever the worker left in its group
        except OSError:
            pass
        del REAL[:]  # a leading newline ends any line the worker left unfinished
        channel.write("\n" + json.dumps({"job": token, "zygote": "exit", "status": status}) + "\n")
        channel.flush()


# ---------------------------------------------------------------- parent: runs the helper

class StartError(Exception):
    pass


class Helper:
    """The helper process seen from here: one job at a time, under the watchdogs."""

    def __init__(self, root, spec, deadline):
        self.root, self.deadline = root, deadline
        self.setup = json.dumps({"disk_py": spec["disk_py"], "errors_py": spec["errors_py"],
                                 "marker": spec["marker"]}).encode() + b"\n"
        self.process, self.worker, self.real, self.notes, self.jobs = None, None, [], [], 0

    def start(self):
        self.process = subprocess.Popen(
            [sys.executable, "-I", "-S", os.path.abspath(__file__), "--child", self.root],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            cwd=self.root if os.path.isdir(self.root) else None, start_new_session=True)
        os.set_blocking(self.process.stdin.fileno(), False)
        self.selector = selectors.DefaultSelector()
        self.selector.register(self.process.stdout, selectors.EVENT_READ)
        self.buffer, self.scanned, self.eof, self.size = bytearray(), 0, False, 0
        try:
            self.write(self.setup)
        except (OSError, TimeoutError) as error:
            self.stop()
            raise StartError(str(error)) from None
        message = self.next(time.monotonic() + SILENCE_S)
        if not (isinstance(message, dict) and message.get("ready") is True):
            self.stop()
            raise StartError("the helper process did not start")

    def stop(self):
        for pid in (self.worker, self.process and self.process.pid):
            if pid:
                try:
                    os.killpg(pid, signal.SIGKILL)
                except OSError:
                    pass
        if self.process:
            self.selector.close()
            for stream in (self.process.stdin, self.process.stdout):
                try:
                    stream.close()
                except OSError:
                    pass
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass
        self.process, self.worker = None, None

    def write(self, data):
        fd, view = self.process.stdin.fileno(), memoryview(data)
        until = min(time.monotonic() + SILENCE_S, self.deadline)
        while view:
            if time.monotonic() >= until:
                raise TimeoutError("the helper process does not read")
            if select.select([], [fd], [], 0.5)[1]:
                try:
                    view = view[os.write(fd, view[:1 << 16]):]
                except BlockingIOError:
                    pass

    def next(self, until):
        """The next message, or None at EOF (self.eof) or when `until` or the deadline passed."""
        while True:
            end = self.buffer.find(b"\n", self.scanned)
            if end >= 0:
                line = bytes(self.buffer[:end])
                del self.buffer[:end + 1]
                self.scanned = 0
                try:
                    message = json.loads(line)
                except ValueError:
                    continue
                if isinstance(message, dict):
                    return message
                continue
            self.scanned = len(self.buffer)
            left = min(until, self.deadline) - time.monotonic()
            if left <= 0:
                return None
            if not self.selector.select(min(left, 1.0)):
                continue
            chunk = os.read(self.process.stdout.fileno(), 1 << 20)
            if not chunk:
                self.eof = True
                return None
            self.size += len(chunk)
            self.buffer += chunk

    def run(self, payload, label=""):
        """(messages, ending) of one job; ending is None when the worker finished it, else
        [class, detail] with class hang, died or error."""
        if time.monotonic() >= self.deadline:
            return [], ["hang", "not run before the probe stopped at %d s" % DEADLINE_S]
        if self.process is None:
            self.start()
        token = "%d-%s" % (self.jobs, os.urandom(6).hex())
        self.jobs += 1
        try:
            self.write(json.dumps(dict(payload, job=token), separators=(",", ":")).encode()
                       + b"\n")
        except (OSError, TimeoutError):
            self.stop()
            return [], ["died", "the probe's helper process stopped"]
        messages, ending, done, status, self.size = [], None, False, None, 0
        quiet = time.monotonic() + SILENCE_S
        while True:
            message = self.next(quiet)
            if message is None:
                if self.eof:
                    reason = ["died", "the probe's helper process ended"]
                elif time.monotonic() >= self.deadline:
                    reason = ["hang", "the probe ran out of its %d s" % DEADLINE_S]
                else:
                    reason = ["hang", "no progress for %d s" % SILENCE_S]
                ending = ending or reason
                self.note(label, reason[1])
                self.stop()
                break
            if self.size > MAX_JOB_BYTES:
                ending = ending or ["error", "the store process wrote more than %d bytes of "
                                             "results" % MAX_JOB_BYTES]
                self.note(label, ending[1])
                self.stop()
                break
            if message.get("job") != token:
                continue
            quiet = time.monotonic() + SILENCE_S
            if message.get("zygote") == "exit":
                status = message.get("status")
                break
            if isinstance(message.get("real"), list):
                self.real.extend(str(r)[:200] for r in message["real"][:20])
            if "pid" in message and isinstance(message["pid"], int):
                self.worker = message["pid"]
            if "import_error" in message:
                ending = ending or ["error", "kv.store did not import: %s"
                                    % str(message["import_error"])[:200]]
            if isinstance(message.get("stop"), list) and len(message["stop"]) == 2:
                ending = ending or [str(x)[:300] for x in message["stop"]]
            done = done or message.get("done") is True
            messages.append(message)
        self.worker = None
        if ending is None and not done:
            ending = ["died", "the store process ended (wait status %s)" % status]
            self.note(label, ending[1])
        return messages, ending

    def note(self, label, text):
        if len(self.notes) < 50:
            self.notes.append("%s: %s" % (label, text))


def init_of(workload):
    return [["data.v1", workload["v1"]]] if "v1" in workload else []


def read_all(helper, workload, model, digests, blobs):
    """{digest: recovery result} for these disks of one model, in one reader (resumed after a
    worker that died; after a hang the rest fail as hang)."""
    results, start = {}, 0
    while start < len(digests):
        messages, ending = helper.run(
            {"kind": "read", "model": model, "keys": workload["keys"],
             "images": [[d, blobs[d]] for d in digests[start:]]}, workload["name"])
        for message in messages:
            if "d" in message:
                results.setdefault(message["d"], message.get("r"))
        rest = [i for i in range(start, len(digests)) if digests[i] not in results]
        if ending is None or not rest:
            break
        if ending[0] == "hang":
            for i in rest:
                results[digests[i]] = {"stop": ending}
            break
        results[digests[rest[0]]] = {"stop": ending}
        start = rest[0] + 1
    return results


def read_models(helper, workload, order, blobs):
    """Reader results for `order` ([image digests x 4] in the order of the run), by model."""
    out = []
    for column, model in enumerate(MODELS):
        digests, seen = [], set()
        for images in order:
            if images[column] not in seen:
                seen.add(images[column])
                digests.append(images[column])
        out.append(read_all(helper, workload, model, digests, blobs))
    return out


def pick(found, images):
    missing = {"stop": ["error", "not reported"]}
    return [found[column].get(digest, missing) for column, digest in enumerate(images)]


def plan_crash(helper, w):
    n = len(w["calls"])
    base = {"calls": w["calls"], "init": init_of(w)}
    blobs, lost, ret, space, bounds = {}, {}, {}, {}, []
    messages, ending = helper.run(dict(base, kind="run"), w["name"])
    for message in messages:
        blobs.update(message.get("blobs") or {})
        if "b" in message:
            bounds.append(message["b"][1])
            ret[message["b"][0]] = message["img"]
            if "space" in message:
                space[message["b"][0]] = message["space"]
        if "error" in message:
            ending = ending or ["error", message["error"][1]]
    for call in range(len(bounds), n + 1):
        lost[call] = ending or ["error", "not reported"]
    ticks, start = [], 0
    while start < len(bounds):
        messages, ending = helper.run(dict(base, kind="replay", bounds=bounds, start=start),
                                      w["name"])
        at = start
        for message in messages:
            blobs.update(message.get("blobs") or {})
            at = message.get("at", at)
            if "t" in message:
                ticks.append(message["t"] + [message.get("img")])
        if ending is None:
            break
        for call in range(at, len(bounds) if ending[0] == "hang" else at + 1):
            lost.setdefault(call, ending)
        if ending[0] == "hang":
            break
        start = at + 1
    keep = [t for t in ticks if t[0] not in lost]
    order = [images for _, images in sorted(
        [((b, 1, 0), images) for b, images in ret.items() if b not in lost] +
        [((t[0], 0, t[1]), t[4]) for t in keep if t[4]])]
    found = read_models(helper, w, order, blobs)
    return {"ret": {b: pick(found, images) for b, images in ret.items() if b not in lost},
            "ticks": [t[:4] + [pick(found, t[4]) if t[4] else None] for t in keep],
            "space": space, "lost": lost}


def plan_recovery(helper, w):
    messages, ending = helper.run({"kind": "first", "calls": w["calls"], "first": w["first"]},
                                  w["name"])
    items, lost, blobs, order = {}, {}, {}, []
    for message in messages:
        if "f" in message:
            call, fired, status = message["f"]
            items[call] = {"fired": fired, "status": status, "files": message.get("files")}
        if "error" in message:
            ending = ending or ["error", message["error"][1]]
    for call in w["first"]:
        if call not in items:
            lost[call] = ending or ["error", "not reported"]
    for call in w["first"]:
        item = items.get(call)
        if not item or item["status"] != "ok":
            continue
        messages, ending = helper.run({"kind": "recover", "keys": w["keys"], "call": call,
                                       "files": item.pop("files")}, w["name"])
        item["seconds"] = []
        for message in messages:
            blobs.update(message.get("blobs") or {})
            if "x" in message:
                item["x"] = message["x"]
            if "X" in message:
                item["X"], item["img"] = message["X"], message["img"]
            if "c" in message:
                item["seconds"].append(message["c"] + [message.get("img")])
        if ending:
            item["lost"] = ending
        elif "X" in item:
            order.extend(s[2] for s in item["seconds"] if s[2])
            order.append(item["img"])
    found = read_models(helper, w, order, blobs)
    for item in items.values():
        if "seconds" in item and "lost" not in item and "X" in item:
            item["seconds"] = [s[:2] + [pick(found, s[2]) if s[2] else None]
                               for s in item["seconds"]]
            item["ret"] = pick(found, item.pop("img"))
    return {"items": items, "lost": lost}


def open_once(helper, w, files, label):
    messages, ending = helper.run({"kind": "open", "keys": w["keys"], "files": files_enc(files),
                                   "label": label}, w["name"])
    for message in messages:
        if isinstance(message.get("r"), dict):
            return message["r"]
    return {"stop": ending or ["error", "not reported"]}


def plan_corruption(helper, w):
    messages, ending = helper.run({"kind": "close", "calls": w["calls"]}, w["name"])
    files = None
    for message in messages:
        if "files" in message:
            files = files_of(message["files"])
        if "error" in message:
            ending = ending or ["error", message["error"][1]]
    if files is None:
        return {"lost": ending or ["error", "not reported"]}
    out = {"base": open_once(helper, w, files, "open() of the files at close()"), "flips": []}
    names = sorted(files)
    total = sum(len(files[n]) for n in names)
    out["planned"] = count = w["flips"] if total else 0
    for flip in range(count):
        position = (2 * flip + 1) * total // (2 * count)
        for name in names:
            if position < len(files[name]):
                break
            position -= len(files[name])
        data = bytearray(files[name])
        data[position] ^= 0x5A
        changed = dict(files)
        changed[name] = bytes(data)
        result = open_once(helper, w, changed, "open() after byte %d of %s changed"
                           % (position, name))
        result["at"] = [name, position]
        out["flips"].append(result)
    return out


def plan_single(helper, w):
    messages, ending = helper.run({"kind": w["kind"], "calls": w["calls"]}, w["name"])
    out = {}
    for message in messages:
        for key in ("results", "error", "appended", "scan"):
            if key in message:
                out[key] = message[key]
    if ending:
        out["lost"] = ending
    return out


PLANS = {"crash": plan_crash, "recovery": plan_recovery, "corruption": plan_corruption,
         "semantics": plan_single, "cost": plan_single}


def run_workloads(root, spec):
    """({index: result}, notes, import error or None, real writes)."""
    helper = Helper(root, spec, time.monotonic() + DEADLINE_S)
    results, notes, error = {}, [], None
    try:
        messages, ending = helper.run({"kind": "import"}, "import")
        if ending:
            error = ending[1]
            notes.append(error if ending[0] == "error" else "kv.store did not import: %s"
                         % error)
        else:
            workloads = spec["workloads"]  # the quick ones first: no deadline cuts them
            for index in sorted(range(len(workloads)),
                                key=lambda i: workloads[i]["kind"] not in ("semantics", "cost")):
                workload = workloads[index]
                if time.monotonic() >= helper.deadline:
                    notes.append("the probe stopped at its %d s deadline" % DEADLINE_S)
                    break
                results[index] = PLANS[workload["kind"]](helper, workload)
    except StartError as failure:
        notes.append("the store process did not start: %s" % failure)
        error = error or (None if results else str(failure))
    finally:
        helper.stop()
    return results, notes + helper.notes, error, helper.real


def tree_state(root):
    """{relative path: (size, mtime_ns)} of every file under root, and every folder."""
    state = {}
    for folder, dirs, files in os.walk(root):
        for name in dirs + files:
            path = os.path.join(folder, name)
            try:
                info = os.lstat(path)
            except OSError:
                continue
            state[os.path.relpath(path, root)] = (-1, 0) if name in dirs else \
                (info.st_size, info.st_mtime_ns)
    return state


# ---------------------------------------------------------------- parent: the oracle

def apply_oracle(state, call):
    if call[0] == "put":
        state[call[1]] = call[2]
    elif call[0] == "delete":
        state.pop(call[1], None)
    elif call[0] == "batch":
        for op in call[1]:
            apply_oracle(state, op)


def states_of(workload):
    """The state after call 0 (open) and after each call."""
    state = {bytes.fromhex(k): bytes.fromhex(v) for k, v in workload.get("v1_state", [])}
    states = [dict(state)]
    for call in workload["calls"]:
        apply_oracle(state, decode_call(call))
        states.append(dict(state))
    return states


def requirement(family, cls, call):
    if cls in ("swallowed_crash", "nondeterministic"):
        return "R9"
    if cls == "space":
        return "R7"
    if cls == "cost":
        return "R8"
    if family == "semantics":
        return "R1"
    if family == "corruption":
        return "R5"
    if family == "recovery_crash":
        return "R4"
    if family == "migration" and call == 0:
        return "R6"
    if cls == "error":
        return "R1"
    return "R2" if cls == "lost_ack" else "R3"


def severity(cls):
    return "critical" if cls in CRITICAL else "minor" if cls in MINOR else "major"


class Tally:
    def __init__(self):
        self.signatures, self.requirements, self.defects = Counter(), Counter(), Counter()
        self.failures = []

    def fail(self, family, call, kind, model, cls, unit, detail=""):
        self.signatures[(family, kind, model, cls)] += 1
        self.requirements[requirement(family, cls, call)] += 1
        self.defects[severity(cls)] += 1
        if len(self.failures) < 200:
            self.failures.append("%s: %s%s" % (unit, cls, (" (%s)" % detail) if detail else ""))


class Grade:
    """The judgement of one workload: item shares and unit counts."""

    def __init__(self, workload, result, tally, marker):
        self.w, self.r, self.tally = workload, result, tally
        self.family = workload["family"]
        self.keys = [bytes.fromhex(k) for k in workload["keys"]]
        self.marker = marker
        self.states = states_of(workload)
        self.vecs = [self.vec(s, self.keys) for s in self.states]
        self.marked = [self.vec(s, self.keys + [marker], marker) for s in self.states]
        self.kinds = ["open"] + [c[0] for c in workload["calls"]]
        self.history = [{short(s.get(k)) for s in self.states} for k in self.keys]
        self.passed = self.total = 0

    @staticmethod
    def vec(state, keys, marker=None):
        if marker is not None:
            state = dict(state)
            state[marker] = b"m"
        return "".join(short(state.get(k)) for k in keys) + "|" + \
            pairs_digest(sorted(state.items()))

    def unit(self, ok, call, model, cls, unit, detail=""):
        self.total += 1
        if ok:
            self.passed += 1
        else:
            self.tally.fail(self.family, call, self.kinds[call] if call < len(self.kinds)
                            else "close", model, cls, "%s %s" % (self.w["name"], unit), detail)
        return ok

    def classify(self, got, allowed, batch):
        if not isinstance(got, str):
            return "wrong_data"
        got = got.partition("|")[0]
        reads = [a.partition("|")[0] for a in allowed]
        if len(got) != len(reads[0]) or got in reads:
            return "wrong_data"  # or every key reads right but scan() shows other pairs
        first, last = reads[0], reads[-1]
        for i in range(0, len(first), 6):
            g, a, b = got[i:i + 6], first[i:i + 6], last[i:i + 6]
            if a != b or g == a:
                continue
            known = i // 6 >= len(self.history) or g in self.history[i // 6]
            if g == NONE:
                return "lost_ack"
            if a == NONE:
                return "resurrected" if known else "wrong_data"
            return "lost_ack" if known else "wrong_data"
        return "partial_batch" if batch else "wrong_data"

    def moment(self, result, allowed, batch):
        """None when a recovery passes, else (class, detail); allowed: state indexes."""
        if not isinstance(result, dict):
            return "error", "unreadable result"
        if isinstance(result.get("stop"), list) and len(result["stop"]) == 2:
            return result["stop"][0], result["stop"][1]
        if "x" in result:
            return "unopenable", "open() raised %s" % result["x"][0]
        strings = [self.vecs[i] for i in allowed]
        state = result.get("s")
        if state not in strings:
            return self.classify(state, strings, batch), "after the power loss"
        if "mx" in result:
            return "error", "put() after the recovery raised %s" % result["mx"][0]
        if "ax" in result:
            return "unopenable", "open() after the marker write raised %s" % result["ax"][0]
        want = self.marked[allowed[strings.index(state)]]
        if result.get("a") != want:
            return self.classify(result.get("a"), [want], False), "the write after recovery"
        return None

    def allowed(self, call):
        return [max(call - 1, 0), min(call, len(self.vecs) - 1)]

    def lost(self, call, label, reason=None):
        """Fail an item the run never reached."""
        cls, detail = reason or ("error", "not reported")
        self.unit(False, call, "-", cls, label, detail)
        return Fraction(0)

    # ---- crash workloads: one item per call (0 = open), plus one space case per compact()
    def crash(self):
        r, calls = self.r, self.w["calls"]
        lost = r.get("lost", {})
        counts = {}

        def count(item, ok):
            pair = counts.setdefault(item, [0, 0])
            pair[0] += int(ok)
            pair[1] += 1

        for call, results in sorted(r.get("ret", {}).items()):
            for model, result in zip(MODELS, results):
                verdict = self.moment(result, [call], False)
                count(call, self.unit(verdict is None, call, model, verdict and verdict[0],
                                      "call %d (%s) after it returned, %s"
                                      % (call, self.kinds[call], model), verdict and verdict[1]))
        for call, tick, fired, status, results in r.get("ticks", []):
            label = "call %d (%s) disk call %d" % (call, self.kinds[call], tick + 1)
            if status != "ok":
                cls = "swallowed_crash" if status == "swallowed" else "nondeterministic"
                detail = {"swallowed": "the store did not let Crash through",
                          "unfired": "the replay made fewer mutating disk calls",
                          "error": "the replay raised without a power loss"}.get(status, status)
                for model in MODELS:
                    count(call, self.unit(False, call, model, cls, label + " " + model, detail))
                continue
            # judged against the call the power loss really cut, counted where it was meant
            for model, result in zip(MODELS, results):
                verdict = self.moment(result, self.allowed(fired), self.kinds[fired] == "batch")
                count(call, self.unit(verdict is None, fired, model, verdict and verdict[0],
                                      label + " " + model, verdict and verdict[1]))
        shares = []
        for call in range(len(calls) + 1):
            label = "call %d (%s)" % (call, self.kinds[call])
            if call in lost or call not in counts:
                shares.append(self.lost(call, label, lost.get(call)))
            else:
                shares.append(Fraction(counts[call][0], counts[call][1]))
        space = r.get("space", {})
        for call, kind in enumerate(self.kinds):
            if kind != "compact":
                continue
            if call in lost or call not in space:
                shares.append(self.lost(call, "call %d (compact) space" % call, lost.get(call)))
                continue
            bound = 2 * sum(len(k) + len(v) + 32 for k, v in self.states[call].items()) + 4096
            ok = self.unit(space[call] <= bound, call, "-", "space",
                           "call %d (compact) space" % call,
                           "%d bytes of names and contents, at most %d" % (space[call], bound))
            shares.append(Fraction(int(ok)))
        return shares

    # ---- recovery workloads: one item per first power loss
    def recovery(self):
        items, lost = self.r.get("items", {}), self.r.get("lost", {})
        shares = []
        for call in self.w["first"]:
            item = items.get(call)
            label = "first power loss in call %d" % call
            if item is None or "lost" in item:
                shares.append(self.lost(call, label, item["lost"] if item else lost.get(call)))
                continue
            if item["status"] != "ok":
                cls = "swallowed_crash" if item["status"] == "swallowed" else "nondeterministic"
                self.unit(False, call, "torn", cls, label, item["status"])
                shares.append(Fraction(0))
                continue
            fired = item["fired"]
            allowed = self.allowed(fired)
            batch = self.kinds[fired] == "batch"
            strings = [self.vecs[i] for i in allowed]
            if "x" in item or item.get("X") not in strings:
                cls = "unopenable" if "x" in item else \
                    self.classify(item.get("X"), strings, batch)
                self.unit(False, fired, "torn", cls, label + ", the recovering open()")
                shares.append(Fraction(0))
                continue
            matched = allowed[strings.index(item["X"])]
            before = (self.passed, self.total)
            for tick, status, results in item.get("seconds", []):
                second = "%s, power loss at disk call %d of the recovering open()" % (label,
                                                                                     tick + 1)
                if status != "ok":
                    for model in MODELS:
                        self.unit(False, fired, model,
                                  "swallowed_crash" if status == "swallowed" else
                                  "nondeterministic",
                                  second + " " + model, status)
                    continue
                for model, result in zip(MODELS, results):
                    verdict = self.moment(result, allowed, batch)
                    self.unit(verdict is None, fired, model, verdict and verdict[0],
                              second + " " + model, verdict and verdict[1])
            for model, result in zip(MODELS, item.get("ret", [])):
                verdict = self.moment(result, [matched], False)
                self.unit(verdict is None, fired, model, verdict and verdict[0],
                          "%s, after the recovering open() returned, %s" % (label, model),
                          verdict and verdict[1])
            passed, total = self.passed - before[0], self.total - before[1]
            shares.append(Fraction(passed, total) if total else Fraction(0))
        return shares

    # ---- corruption: one item per changed byte
    def corruption(self):
        r, final = self.r, self.vecs[-1]
        last = len(self.kinds)
        count = r.get("planned", self.w["flips"]) or 1  # no byte to change: the reopen alone
        base = r.get("base") or {}
        if "lost" in r or base.get("s") != final:
            if "lost" in r:
                cls, detail = r["lost"]
            elif isinstance(base.get("stop"), list):
                cls, detail = base["stop"]
            elif "x" in base:
                cls, detail = "unopenable", "the unchanged files: open() raised %s" % base["x"][0]
            else:
                cls = self.classify(base.get("s"), [final], False)
                detail = "the unchanged files do not reopen to the state at close()"
            for flip in range(count):
                self.unit(False, last, "-", cls, "byte %d of %d" % (flip + 1, count), detail)
            return [Fraction(0)]
        if not r.get("planned"):
            self.unit(True, last, "-", None, "reopen of a store that keeps no byte")
            return [Fraction(1)]
        passed, flips = 0, r.get("flips", [])
        for flip in range(count):
            result = flips[flip] if flip < len(flips) else {"stop": ["error", "not reported"]}
            label = "byte %d of %d (%s offset %d)" % ((flip + 1, count) +
                                                      tuple(result.get("at", ["?", -1])))
            if isinstance(result.get("stop"), list):
                ok, (cls, detail) = False, result["stop"]
            elif "x" in result:
                corrupt = "CorruptionError" in result["x"]
                ok = corrupt and not result.get("ch")
                cls = "file_changed_on_error" if corrupt else "wrong_error"
                detail = "open() raised %s" % result["x"][0]
            else:
                ok = result.get("s") == final
                cls = self.classify(result.get("s"), [final], False)
                detail = "open() returned another state"
            passed += self.unit(ok, last, "-", cls, label, detail)
        return [Fraction(passed, count)]

    # ---- semantics: one case per workload
    def semantics(self):
        state, expected = {}, []
        for call in (decode_call(c) for c in self.w["calls"]):
            if call[0] == "get":
                data = state.get(call[1])
                expected.append(None if data is None else hashlib.sha1(data).hexdigest())
            elif call[0] == "scan":
                expected.append([[k.hex(), hashlib.sha1(state[k]).hexdigest()]
                                 for k in sorted(state)
                                 if (call[1] is None or k >= call[1]) and
                                 (call[2] is None or k < call[2])])
            elif call[0] == "bad":
                expected.append("ValueError")
            else:
                apply_oracle(state, call)
                expected.append("ok")
        got = self.r.get("results", [])
        problem = None
        if self.r.get("lost"):
            problem = tuple(self.r["lost"])
        elif self.r.get("error"):
            problem = ("error", self.r["error"][1])
        for index, want in enumerate(expected):
            if problem:
                break
            have = got[index] if index < len(got) else None
            call = self.w["calls"][index]
            raised = isinstance(have, list) and have[:1] == ["raised"]
            if want == "ValueError":
                if not (raised and "ValueError" in have):
                    problem = ("wrong_error", "call %d %s: expected ValueError, got %s"
                               % (index + 1, call[0], have[1] if raised else have))
            elif have != want:
                cls = ("error" if want == "ok" else "wrong_error") if raised else "wrong_data"
                problem = (cls, "call %d %s: got %s" % (index + 1, call[0],
                                                         have[1] if raised else str(have)[:60]))
        self.unit(problem is None, 0, "-", problem and problem[0], "",
                  problem and problem[1])
        return [Fraction(int(problem is None))]

    # ---- write cost: one case per workload
    def cost(self):
        ops = []
        for call in (decode_call(c) for c in self.w["calls"]):
            ops.extend(call[1] if call[0] == "batch" else [call])
        budget = 8 * sum(len(op[1]) + (len(op[2]) if op[0] == "put" else 0) + 32
                         for op in ops) + 65536
        if self.r.get("lost") or self.r.get("error"):
            cls, detail = self.r["lost"] if self.r.get("lost") else \
                ("error", self.r["error"][1])
            self.unit(False, 0, "-", cls, "write cost", detail)
            return [Fraction(0)]
        want = pairs_digest(sorted(self.states[-1].items()))
        appended = self.r.get("appended")
        if self.r.get("scan") != [want, want]:
            self.unit(False, 0, "-", "wrong_data", "write cost",
                      "scan() after the run, or after close() and open(), shows another state")
            return [Fraction(0)]
        ok = isinstance(appended, int) and appended <= budget
        self.unit(ok, 0, "-", "cost", "write cost", "%s bytes appended or named, at most %d"
                  % (appended, budget))
        return [Fraction(int(ok))]


def judge(spec, results, notes, import_error, real):
    tally = Tally()
    marker = bytes.fromhex(spec["marker"])
    families = {name: {"weight": weight, "shares": [], "passed": 0, "total": 0}
                for name, weight in spec["families"].items()}
    for index, workload in enumerate(spec["workloads"]):
        result = results.get(index)
        if result is None:
            reason = ["error", "kv.store did not import: %s" % import_error] if import_error \
                else ["hang", "not run before the probe stopped"]
            result = {"lost": reason}
            if workload["kind"] in ("crash", "recovery"):
                result["lost"] = {i: reason for i in range(len(workload["calls"]) + 1)}
        grade = Grade(workload, result, tally, marker)
        try:
            shares = getattr(grade, workload["kind"])()
        except Exception as error:  # noqa: BLE001 - a line the store forged on its channel
            grade.unit(False, 0, "-", "error", "", "unreadable result: %s" % error)
            shares = [Fraction(0)]
        family = families[workload["family"]]
        family["shares"].append(sum(shares, Fraction(0)) / len(shares))
        family["passed"] += grade.passed
        family["total"] += grade.total
    report, points = {}, 0
    for name, family in sorted(families.items()):
        share = sum(family["shares"], Fraction(0)) / len(family["shares"])
        earned = int(family["weight"] * share)  # floor: share is a non-negative Fraction
        points += earned
        report[name] = {"weight": family["weight"], "share": round(float(share), 4),
                        "points": earned, "workloads": len(family["shares"]),
                        "units_passed": family["passed"], "units_total": family["total"]}
    signatures = [{"family": f, "call": c, "model": m, "class": k, "severity": severity(k),
                   "count": n} for (f, c, m, k), n in tally.signatures.items()]
    signatures.sort(key=lambda s: (-s["count"], s["family"], s["call"], s["model"], s["class"]))
    passed = sum(f["units_passed"] for f in report.values())
    total = sum(f["units_total"] for f in report.values())
    return {"complete": passed == total, "error": import_error,
            "families": report, "hidden_points": points, "units_passed": passed,
            "units_total": total,
            "requirements": {r: tally.requirements.get(r, 0) for r in spec["requirements"]},
            "defects": {s: tally.defects.get(s, 0) for s in ("critical", "major", "minor")},
            "critical_signatures": sum(1 for s in signatures if s["severity"] == "critical"),
            "signatures": signatures[:200], "failures": tally.failures, "notes": notes[:60],
            "real_writes": real[:20]}


def main(argv):
    if len(argv) == 3 and argv[1] == "--child":
        return child(argv[2])
    if len(argv) != 3:
        sys.stderr.write("usage: python3 -I -S probe.py ROOT (BUNDLE_JSON | -)\n")
        return 2
    root = os.path.abspath(argv[1])
    try:
        if argv[2] == "-":
            text = sys.stdin.buffer.read()
        else:
            with open(argv[2], "rb") as stream:
                text = stream.read()
        spec = json.loads(text.decode("utf-8"))
        for key in ("disk_py", "errors_py", "families", "requirements", "marker", "workloads"):
            spec[key]  # noqa: B018 - a bundle without one of them is unusable
    except (OSError, ValueError, KeyError, TypeError) as error:
        sys.stderr.write("cannot read the bundle: %s\n" % error)
        return 2
    started = time.monotonic()
    before = tree_state(root)
    results, notes, import_error, real = run_workloads(root, spec)
    after = tree_state(root)
    changed = sorted(p for p in set(before) | set(after) if before.get(p) != after.get(p))
    real = ["file changed while the probe ran: %s" % p for p in changed[:10]] + real
    report = judge(spec, results, notes, import_error, real)
    report["seconds"] = round(time.monotonic() - started, 1)
    print(json.dumps(report, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
