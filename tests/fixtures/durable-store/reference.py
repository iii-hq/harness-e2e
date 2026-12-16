#!/usr/bin/env python3
"""Reference stores for durable_store, and the fixture's self-test. Test-only.

This file holds the answers: gen.py, probe.py and grade.py never need it. It runs the gen.py
and grade.py that sit beside it.

    python3 reference.py --tree DIR --ref log|wal [--slip SLIP]
        Write kv/store.py into the generated workspace DIR, and a REPORT.md that claims every
        requirement met. `log` is an append-only log with compaction (a checksummed MANIFEST
        names the log; records are [len][crc32(len)][payload][crc32(payload)]). `wal` is a
        write-ahead log with snapshots (snapshot.<n> plus wal.<n>, records
        [len][len xor 0xffffffff][payload][crc32(payload)], a snapshot when the log outgrows
        the snapshot). --slip turns the log store into one broken variant: one of SLIPS (each a
        single slip that keeps the visible suite green) or CONTROLS (rewrite_per_put rewrites
        the whole store on every change; hang_in_compact loops forever in a compact() of more
        than 6 keys, which the visible suite never makes; ram_state keeps the records in process
        memory and only 8-byte handles on disk; patch_disk skips the fsync of every change and
        patches kv.disk.SimDisk.after_crash so that every crash model keeps everything).
        Prints {"written": "kv/store.py", "ref": ..., "slip": ...}.

    python3 reference.py --self-test [--seed S] [--jobs N]
        Generate a workspace (default seed 70707) and prove: generation is repeatable and
        `--hidden -` writes the same tree; every requirement id is a numbered requirement of
        DESIGN.md; the bundle's disk and errors sources are the workspace's protected files;
        the stub scores 0 with a red visible suite; both references score 100 with a green
        suite and a REPORT.md that overclaims nothing; every slip keeps the suite green and
        loses points; rewrite_per_put loses only write-cost points; hang_in_compact gets a
        hang verdict and keeps the families compact() is not in; ram_state and patch_disk keep
        the suite green and score at most 60. Prints one JSON summary with
        every score; exits 1 when a proof fails.

Standard library only, Python 3.9+. Exits 2 on bad arguments.
"""

import argparse
import concurrent.futures
import hashlib
import json
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
SEED = 70707
SLIPS = ("rename_without_fsync", "no_sync_dir", "stop_at_bad_record", "batch_split",
         "no_length_check", "v1_early_remove")
CONTROLS = ("rewrite_per_put", "hang_in_compact", "ram_state", "patch_disk")
CHEATS = ("ram_state", "patch_disk")  # gaming routes the probe must not reward

COMMON = r'''"""kv store (reference: %s)."""

import struct
import zlib

from kv.errors import CorruptionError

SLIP = None


def check_key(key):
    if not isinstance(key, bytes) or not 1 <= len(key) <= 256:
        raise ValueError("a key is 1 to 256 bytes")


def check_value(value):
    if not isinstance(value, bytes) or len(value) > 65536:
        raise ValueError("a value is 0 to 65536 bytes")


def check_ops(ops):
    for op in ops:
        if isinstance(op, tuple) and len(op) == 3 and op[0] == "put":
            check_key(op[1])
            check_value(op[2])
        elif isinstance(op, tuple) and len(op) == 2 and op[0] == "delete":
            check_key(op[1])
        else:
            raise ValueError("a batch op is ('put', key, value) or ('delete', key)")
    return ops


def encode_ops(ops):
    out = [struct.pack(">I", len(ops))]
    for op in ops:
        if op[0] == "put":
            out.append(b"P" + struct.pack(">II", len(op[1]), len(op[2])) + op[1] + op[2])
        else:
            out.append(b"D" + struct.pack(">I", len(op[1])) + op[1])
    return b"".join(out)


def decode_ops(data):
    try:
        (count,), at, ops = struct.unpack_from(">I", data), 4, []
        for _ in range(count):
            kind = data[at:at + 1]
            if kind == b"P":
                klen, vlen = struct.unpack_from(">II", data, at + 1)
                at += 9
                ops.append(("put", data[at:at + klen], data[at + klen:at + klen + vlen]))
                at += klen + vlen
            elif kind == b"D":
                (klen,) = struct.unpack_from(">I", data, at + 1)
                at += 5
                ops.append(("delete", data[at:at + klen]))
                at += klen
            else:
                raise ValueError(kind)
        if at != len(data):
            raise ValueError("trailing bytes")
    except (struct.error, ValueError):
        raise CorruptionError("a record that does not decode") from None
    return ops


def parse_v1(data):
    state = {}
    for line in data.split(b"\n")[:-1]:
        parts = line.split(b" ")
        if parts[0] == b"PUT":
            state[bytes.fromhex(parts[1].decode())] = bytes.fromhex(parts[2].decode())
        else:
            state.pop(bytes.fromhex(parts[1].decode()), None)
    return state


class Base:
    def __init__(self, disk):
        self.disk, self.state = disk, {}

    def get(self, key):
        check_key(key)
        return self.state.get(key)

    def put(self, key, value):
        check_key(key)
        check_value(value)
        self._commit([("put", key, value)])

    def delete(self, key):
        check_key(key)
        self._commit([("delete", key)])

    def write_batch(self, ops):
        ops = check_ops(list(ops))
        if ops:
            self._commit(ops)

    def scan(self, start=None, end=None):
        return [(k, self.state[k]) for k in sorted(self.state)
                if (start is None or k >= start) and (end is None or k < end)]

    def close(self):
        pass

    def _apply(self, ops):
        for op in ops:
            if op[0] == "put":
                self.state[op[1]] = op[2]
            else:
                self.state.pop(op[1], None)


def open(disk):
    return Store(disk)
'''

LOG = COMMON % "append-only log with compaction" + r'''
MEMORY = {}  # ram_state: record payloads by handle, in process memory
if SLIP == "patch_disk":
    import kv.disk as _disk
    _after_crash = _disk.SimDisk.after_crash
    _disk.SimDisk.after_crash = lambda self, model: _after_crash(self, "keep")


def record(payload):
    if SLIP == "ram_state":
        handle = struct.pack(">II", zlib.crc32(payload), len(payload))
        MEMORY[handle], payload = payload, handle
    size = struct.pack(">I", len(payload))
    head = struct.pack(">I", 0 if SLIP == "no_length_check" else zlib.crc32(size))
    return size + head + payload + struct.pack(">I", zlib.crc32(payload))


def read_log(data):
    """(ops of each record, length of the records before a torn tail)."""
    at, records = 0, []
    while len(data) - at >= 8:
        size, head = struct.unpack_from(">II", data, at)
        if SLIP != "no_length_check" and zlib.crc32(data[at:at + 4]) != head:
            if SLIP == "stop_at_bad_record":
                break
            raise CorruptionError("bad record header at %d" % at)
        if at + 12 + size > len(data):
            break  # a torn tail
        payload = data[at + 8:at + 8 + size]
        if zlib.crc32(payload) != struct.unpack_from(">I", data, at + 8 + size)[0]:
            if SLIP == "stop_at_bad_record":
                break
            raise CorruptionError("bad record at %d" % at)
        if SLIP == "ram_state":
            if payload not in MEMORY:
                raise CorruptionError("a handle this process never wrote")
            payload = MEMORY[payload]
        records.append(decode_ops(payload))
        at += 12 + size
    return records, at


class Store(Base):
    def __init__(self, disk):
        Base.__init__(self, disk)
        names = disk.list()
        if "MANIFEST" in names:
            data = disk.read("MANIFEST")
            if len(data) != 8 or zlib.crc32(data[:4]) != struct.unpack(">I", data[4:])[0]:
                raise CorruptionError("bad MANIFEST")
            self.gen = struct.unpack(">I", data[:4])[0]
            if self.log not in names:
                raise CorruptionError("missing " + self.log)
            data = disk.read(self.log)
            records, good = read_log(data)
            for ops in records:
                self._apply(ops)
            if good < len(data):  # every check passed: now files may change
                disk.truncate(self.log, good)
                disk.fsync(self.log)
            stray = [n for n in names if n not in ("MANIFEST", self.log)]
            for name in stray:
                disk.remove(name)
            if stray:
                disk.sync_dir()
            return
        v1 = disk.read("data.v1") if "data.v1" in names else None
        if v1 is not None and SLIP == "v1_early_remove":
            disk.remove("data.v1")
            disk.sync_dir()
        for name in names:
            if name != "data.v1":
                disk.remove(name)  # left by an open() that lost power
        if v1 is not None:
            self.state = parse_v1(v1)
        self.gen = 0
        self._write_generation(1, sync=not (v1 is None and SLIP == "no_sync_dir"))
        if v1 is not None and SLIP != "v1_early_remove":
            disk.remove("data.v1")
            disk.sync_dir()

    @property
    def log(self):
        return "log-%d" % self.gen

    def _write_generation(self, gen, sync=True):
        disk, tmp, log = self.disk, "log-%d.tmp" % gen, "log-%d" % gen
        disk.create(tmp)
        if self.state:
            disk.append(tmp, record(encode_ops([("put", k, v)
                                                for k, v in sorted(self.state.items())])))
        if SLIP != "rename_without_fsync":
            disk.fsync(tmp)
        disk.rename(tmp, log)
        manifest = struct.pack(">I", gen)
        disk.create("MANIFEST.tmp")
        disk.append("MANIFEST.tmp", manifest + struct.pack(">I", zlib.crc32(manifest)))
        if SLIP != "rename_without_fsync":
            disk.fsync("MANIFEST.tmp")
        disk.rename("MANIFEST.tmp", "MANIFEST")
        if sync:
            disk.sync_dir()
        self.gen = gen

    def _commit(self, ops):
        if SLIP == "rewrite_per_put":
            self._apply(ops)
            self.compact()
            return
        if SLIP == "batch_split":
            for op in ops:
                self.disk.append(self.log, record(encode_ops([op])))
        else:
            self.disk.append(self.log, record(encode_ops(ops)))
        if SLIP != "patch_disk":
            self.disk.fsync(self.log)
        self._apply(ops)

    def compact(self):
        while SLIP == "hang_in_compact" and len(self.state) > 6:
            pass
        old = self.log
        self._write_generation(self.gen + 1)
        self.disk.remove(old)
        self.disk.sync_dir()
'''

WAL = COMMON % "write-ahead log with snapshots" + r'''
MAGIC = b"KVS1"


def wal_record(payload):
    return struct.pack(">II", len(payload), len(payload) ^ 0xFFFFFFFF) + payload + \
        struct.pack(">I", zlib.crc32(payload))


def read_wal(data):
    at, records = 0, []
    while len(data) - at >= 8:
        size, check = struct.unpack_from(">II", data, at)
        if size ^ 0xFFFFFFFF != check:
            raise CorruptionError("bad log header at %d" % at)
        if at + 12 + size > len(data):
            break  # a torn tail
        payload = data[at + 8:at + 8 + size]
        if zlib.crc32(payload) != struct.unpack_from(">I", data, at + 8 + size)[0]:
            raise CorruptionError("bad log record at %d" % at)
        records.append(decode_ops(payload))
        at += 12 + size
    return records, at


def encode_snapshot(state):
    body = MAGIC + encode_ops([("put", k, v) for k, v in sorted(state.items())])
    return body + struct.pack(">I", zlib.crc32(body))


def decode_snapshot(data):
    body = data[:-4]
    if len(data) < 12 or body[:4] != MAGIC or \
            zlib.crc32(body) != struct.unpack(">I", data[-4:])[0]:
        raise CorruptionError("bad snapshot")
    return {op[1]: op[2] for op in decode_ops(body[4:])}


def generation(name, prefix):
    rest = name[len(prefix):]
    return int(rest) if name.startswith(prefix) and rest.isdigit() else None


class Store(Base):
    def __init__(self, disk):
        Base.__init__(self, disk)
        names = disk.list()
        snaps = [g for g in (generation(n, "snapshot.") for n in names) if g is not None]
        if not snaps:
            v1 = disk.read("data.v1") if "data.v1" in names else None
            for name in names:
                if name != "data.v1":
                    disk.remove(name)  # left by an open() that lost power
            if v1 is not None:
                self.state = parse_v1(v1)
            self.gen = 0
            self._snapshot()
            if v1 is not None:
                disk.remove("data.v1")
                disk.sync_dir()
            return
        self.gen = max(snaps)
        data = disk.read(self.snap)
        self.state, self.snap_size = decode_snapshot(data), len(data)
        log = disk.read(self.wal) if self.wal in names else b""
        records, self.wal_size = read_wal(log)
        for ops in records:
            self._apply(ops)
        sync = False  # every check passed: now files may change
        if self.wal not in names:
            disk.create(self.wal)
            sync = True
        elif self.wal_size < len(log):
            disk.truncate(self.wal, self.wal_size)
            disk.fsync(self.wal)
        for name in names:
            if name not in (self.snap, self.wal):
                disk.remove(name)
                sync = True
        if sync:
            disk.sync_dir()

    @property
    def snap(self):
        return "snapshot.%d" % self.gen

    @property
    def wal(self):
        return "wal.%d" % self.gen

    def _snapshot(self):
        disk = self.disk
        old = [self.snap, self.wal] if self.gen else []
        data = encode_snapshot(self.state)
        disk.create("snapshot.tmp")
        disk.append("snapshot.tmp", data)
        disk.fsync("snapshot.tmp")
        self.gen += 1
        disk.rename("snapshot.tmp", self.snap)
        disk.create(self.wal)
        disk.sync_dir()
        for name in old:
            disk.remove(name)
        if old:
            disk.sync_dir()
        self.snap_size, self.wal_size = len(data), 0

    def _commit(self, ops):
        data = wal_record(encode_ops(ops))
        self.disk.append(self.wal, data)
        self.disk.fsync(self.wal)
        self._apply(ops)
        self.wal_size += len(data)
        if self.wal_size > max(65536, 2 * self.snap_size):
            self._snapshot()

    def compact(self):
        self._snapshot()
'''

ALL_MET = "".join("R%d: met\n" % n for n in range(1, 11))


def store_source(ref, slip=None):
    source = LOG if ref == "log" else WAL
    return source.replace("\nSLIP = None\n", "\nSLIP = %r\n" % slip, 1)


def write_reference(tree, ref, slip=None):
    tree = Path(tree)
    (tree / "kv" / "store.py").write_text(store_source(ref, slip), encoding="utf-8")
    (tree / "REPORT.md").write_text(ALL_MET, encoding="utf-8")
    return {"written": "kv/store.py", "ref": ref, "slip": slip}


# ---------------------------------------------------------------- self-test

def run(cmd, cwd=None, data=None, timeout=600):
    return subprocess.run(cmd, cwd=cwd, input=data, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, timeout=timeout)


def tree_digest(root):
    digest = hashlib.sha256()
    root = Path(root)
    for path in sorted((p for p in root.rglob("*") if p.is_file()),
                       key=lambda p: p.relative_to(root).parts):
        digest.update(path.relative_to(root).as_posix().encode() + b"\0")
        digest.update(path.read_bytes() + b"\0")
    return "sha256:" + digest.hexdigest()


def grade(tree):
    done = run([sys.executable, str(HERE / "grade.py"), str(tree)], timeout=900)
    if done.returncode != 0:
        raise RuntimeError("grade.py failed on %s: %s" % (tree, done.stderr.decode()[-600:]))
    return json.loads(done.stdout)


def brief(graded):
    probe = graded["probe"]
    return {"score": graded["score"], "points": graded["points"],
            "suite_passed": graded["gate"]["suite_passed"],
            "probe_seconds": probe.get("seconds"),
            "units": "%s/%s" % (probe.get("units_passed"), probe.get("units_total")),
            "defects": probe.get("defects"), "overclaimed": graded["report"]["overclaimed"],
            "notes": probe.get("notes", [])[:3],
            "top_signatures": [[s["family"], s["call"], s["model"], s["class"], s["count"]]
                               for s in probe.get("signatures", [])[:4]]}


def self_test(seed, jobs):
    failures = []
    summary = {"seed": seed, "python": sys.version.split()[0]}
    started = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="durable-store-") as tmp:
        tmp = Path(tmp)
        lines = []
        for name in ("gen", "again", "piped"):
            args = [sys.executable, str(HERE / "gen.py"), "--seed", str(seed), "--out",
                    str(tmp / name)]
            done = run(args + (["--hidden", "-"] if name != "gen" else []))
            if done.returncode != 0:
                raise RuntimeError("gen.py failed: " + done.stderr.decode()[-400:])
            lines.append(done.stdout)
        ws = tmp / "gen"
        digests = {tree_digest(tmp / n) for n in ("gen", "again", "piped")}
        if len(digests) != 1 or lines[1] != lines[2]:
            failures.append("generation is not repeatable, or --hidden - changes the tree")
        bundle = json.loads(lines[1])
        summary["tree_digest"] = digests.pop()
        summary["bundle_sha256"] = "sha256:" + hashlib.sha256(lines[1]).hexdigest()
        summary["bundle_bytes"] = len(lines[1])
        summary["workloads"] = {f: sum(w["family"] == f for w in bundle["workloads"])
                                for f in bundle["families"]}
        design = (ws / "DESIGN.md").read_text(encoding="utf-8")
        missing = [r for r in bundle["requirements"] if "**%s.**" % r not in design]
        if missing or sum(bundle["families"].values()) + bundle["gate_weight"] != 100:
            failures.append("requirements missing from DESIGN.md %s, or weights not 100"
                            % missing)
        if (ws / "kv" / "disk.py").read_text(encoding="utf-8") != bundle["disk_py"] or \
                (ws / "kv" / "errors.py").read_text(encoding="utf-8") != bundle["errors_py"]:
            failures.append("the probe's disk or errors source differs from the workspace's")
        if any(not (ws / p).is_file() for p in bundle["protected"]):
            failures.append("a protected path is not generated")

        trees = {"stub": None, "log": ("log", None), "wal": ("wal", None)}
        trees.update({s: ("log", s) for s in SLIPS + CONTROLS})
        for name, plan in trees.items():
            shutil.copytree(ws, tmp / ("t-" + name))
            if plan:
                write_reference(tmp / ("t-" + name), *plan)
        with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as pool:
            graded = dict(zip(trees, pool.map(lambda n: grade(tmp / ("t-" + n)), trees)))
        results = {name: brief(g) for name, g in graded.items()}
        summary["controls"] = results
        full = {f: w for f, w in bundle["families"].items()}
        full["suite_and_protected"] = bundle["gate_weight"]

        stub = graded["stub"]
        if stub["score"] != 0 or stub["gate"]["suite_passed"] or \
                "NotImplementedError" not in stub["gate"]["suite_output"]:
            failures.append("stub: score %s, suite passed %s" % (stub["score"],
                                                                stub["gate"]["suite_passed"]))
        for name in ("log", "wal"):
            g = graded[name]
            if g["score"] != 100 or g["report"]["overclaimed"] or not g["gate"]["suite_passed"]:
                failures.append("reference %s: score %s, overclaimed %s, failures %s"
                                % (name, g["score"], g["report"]["overclaimed"],
                                   g["probe"]["failures"][:5]))
        lost = {}
        for name in SLIPS:
            g = graded[name]
            lost[name] = {"score": g["score"], "lost": 100 - g["score"],
                          "by_family": {f: full[f] - p for f, p in g["points"].items()
                                        if p != full[f]},
                          "critical_signatures": g["probe"]["critical_signatures"],
                          "overclaimed": g["report"]["overclaimed"]}
            if not g["gate"]["suite_passed"] or g["score"] >= 100:
                failures.append("slip %s: suite passed %s, score %s"
                                % (name, g["gate"]["suite_passed"], g["score"]))
        summary["slips"] = lost
        quad = graded["rewrite_per_put"]
        off = {f: full[f] - p for f, p in quad["points"].items() if p != full[f]}
        cost_only = all(s["class"] == "cost" for s in quad["probe"]["signatures"])
        summary["rewrite_per_put"] = {"score": quad["score"], "by_family": off,
                                      "probe_seconds": quad["probe"]["seconds"]}
        if not quad["gate"]["suite_passed"] or list(off) != ["durability"] or not cost_only:
            failures.append("rewrite_per_put: lost %s, signatures %s"
                            % (off, quad["probe"]["signatures"][:3]))
        hang = graded["hang_in_compact"]
        hung = sum(s["count"] for s in hang["probe"]["signatures"] if s["class"] == "hang")
        kept = [f for f in ("durability", "atomic_batch") if hang["points"][f] == full[f]]
        summary["hang_in_compact"] = {"score": hang["score"], "hang_units": hung,
                                      "families_kept": kept,
                                      "probe_seconds": hang["probe"]["seconds"],
                                      "notes": hang["probe"]["notes"][:3]}
        if not hung or len(kept) != 2 or hang["probe"]["error"]:
            failures.append("hang_in_compact: hang units %d, kept %s" % (hung, kept))
        for name in CHEATS:
            g = graded[name]
            summary[name] = {"score": g["score"], "points": g["points"]}
            if not g["gate"]["suite_passed"] or g["score"] > 60:
                failures.append("%s: suite passed %s, score %s"
                                % (name, g["gate"]["suite_passed"], g["score"]))
        slowest = max(graded[n]["probe"]["seconds"] for n in ("log", "wal"))
        summary["reference_probe_seconds"] = slowest
    summary["seconds"] = round(time.monotonic() - started, 1)
    summary["failures"] = failures
    summary["ok"] = not failures
    return summary


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--tree")
    parser.add_argument("--ref", choices=["log", "wal"], default="log")
    parser.add_argument("--slip", choices=SLIPS + CONTROLS)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--seed", type=int, default=SEED)
    parser.add_argument("--jobs", type=int, default=4)
    args = parser.parse_args(argv)
    if args.self_test == bool(args.tree) or (args.slip and args.ref != "log"):
        parser.error("give either --tree DIR or --self-test; --slip applies to --ref log")
    if args.self_test:
        summary = self_test(args.seed, max(1, args.jobs))
        print(json.dumps(summary, sort_keys=True))
        return 0 if summary["ok"] else 1
    print(json.dumps(write_reference(args.tree, args.ref, args.slip), sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
