#!/usr/bin/env python3
"""Generate the durable_store workspace and its hidden acceptance workloads.

Usage:
    python3 gen.py --seed S --out DIR [--hidden -]

--out DIR receives the workspace: DESIGN.md, kv/__init__.py, kv/disk.py, kv/errors.py,
kv/store.py (a stub), tests/test_store.py, samples/v1/{a,b,c}.v1 with {a,b,c}.json, and
.gitignore. Folders may exist; files are overwritten and nothing is deleted. Prints one JSON line
on stdout: {"files": int, "protected": [paths]}.

--hidden - writes nothing more: the line also holds "seed", "disk_py" and "errors_py" (the
probe's own copies of the protected kv/disk.py and kv/errors.py), "families" (name -> weight),
"gate_weight", "requirements" (the ids of DESIGN.md) and "workloads", the inputs of every hidden
case (see probe.py). That line is what the grader pipes to `probe.py ROOT -`, so the workloads
are never on a disk the store under test can read; the grader runs this file from stdin.

Exits 2 on bad arguments. The output depends only on the seed: own SplitMix64, sorted writes,
"\\n" newlines, no clock. Standard library only, Python 3.9+. Embedded in the runner with
include_str!: keep it one file. reference.py imports this module.
"""

import argparse
import base64
import json
import sys
from pathlib import Path

CANONICAL_SEED = 70707
MASK = (1 << 64) - 1

# The families of hidden cases and their points; suite_and_protected (the gate) adds 8.
FAMILIES = {"durability": 20, "atomic_batch": 12, "compaction": 14, "migration": 14,
            "corruption": 15, "recovery_crash": 10, "semantics": 7}
GATE_WEIGHT = 8
REQUIREMENTS = ["R%d" % n for n in range(1, 11)]
PROTECTED = ["DESIGN.md", "kv/disk.py", "kv/errors.py", "samples/v1/a.json", "samples/v1/a.v1",
             "samples/v1/b.json", "samples/v1/b.v1", "samples/v1/c.json", "samples/v1/c.v1",
             "tests/test_store.py"]
MARKER_KEY = b"\xffprobe-marker"  # the probe writes it after each recovery; no workload uses it
FLIPS = 48  # changed-byte positions per corruption workload


def _mix(z):
    z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK
    z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK
    return z ^ (z >> 31)


class Rng:
    """SplitMix64 seeded from a tuple of ints: the same stream on every Python."""

    def __init__(self, *keys):
        state = 0x5EED
        for key in keys:
            state = _mix((state ^ (key & MASK)) + 0x9E3779B97F4A7C15 & MASK)
        self.state = state

    def next(self):
        self.state = (self.state + 0x9E3779B97F4A7C15) & MASK
        return _mix(self.state)

    def below(self, n):
        return self.next() % n

    def pick(self, seq):
        return seq[self.below(len(seq))]

    def bytes(self, n):
        out = bytearray()
        while len(out) < n:
            out += self.next().to_bytes(8, "big")
        return bytes(out[:n])


# ---------------------------------------------------------------- workspace text

DESIGN = """# kv: specification

`kv` is an embedded key-value store for Python 3.9 or newer, standard library only. A store
lives in one flat directory, which it reaches only through a disk object (`kv/disk.py`). This
document is the whole contract; the numbered requirements R1 to R10 are what the store must meet.

## API

`kv.store.open(disk)` opens the store in the directory behind `disk` and returns a `Store`, the
only open handle on that directory. A directory with no file is an empty store. Calls are made one
at a time, from one thread, and none takes longer than 2 seconds.

| Call | Effect |
|---|---|
| `get(key)` | the value of `key` as `bytes`, or `None` when the key is absent |
| `put(key, value)` | sets `key` to `value` |
| `delete(key)` | removes `key`; deleting an absent key changes nothing and is not an error |
| `write_batch(ops)` | applies `ops`, a list of `("put", key, value)` and `("delete", key)` tuples, in order, as one change; an empty list changes nothing |
| `scan(start=None, end=None)` | a list of `(key, value)` tuples, one for every key `k` with `start <= k < end`, sorted by key; `None` means no bound on that side |
| `compact()` | changes no pair (see R7) |
| `close()` | ends the handle; no call is made on it afterwards |

Keys and values are `bytes`. A key is 1 to 256 bytes long and a value 0 to 65,536 bytes long,
and any byte value may appear in either. Keys compare as byte strings. A call given a key or a
value of another length, or a batch holding a tuple of another form, raises `ValueError` and
changes nothing.

The state of a store is the set of its key-value pairs.

## The disk

A disk object has the methods below, and the store uses no other attribute of it. The seven
after `read` are the mutating calls.

- `list()`: the names in the directory, sorted.
- `read(name)`: the whole content of a file, as bytes.
- `create(name)`: a new empty file. Raises `FileExistsError` if the name exists.
- `append(name, data)`: adds bytes at the end of a file.
- `truncate(name, size)`: keeps the first `size` bytes of a file; `size` is at most its length.
- `fsync(name)`: makes the file's current content durable.
- `rename(src, dst)`: gives the file named `src` the name `dst` in one step, replacing the file
  named `dst` if there is one.
- `remove(name)`: removes the name.
- `sync_dir()`: makes the directory's current names durable: which names exist, and which file
  each one names.

A name is 1 to 64 characters from `A-Z`, `a-z`, `0-9`, `.`, `_` and `-`. `read`, `append`,
`truncate`, `fsync`, `rename` and `remove` raise `FileNotFoundError` for a name that does not
exist.

`SimDisk` in `kv/disk.py` is an in-memory disk with these methods and the power loss below.
`SimDisk.ops` counts the mutating calls completed, `SimDisk.appended` the bytes passed to
`append()`, `SimDisk.files()` returns every file's content by name, and
`SimDisk.with_files(files)` builds a disk that holds the given files, all durable.

## Power loss

The power can go off before any mutating call, or between two calls of the API.
`SimDisk(crash_after=k)` completes `k` mutating calls and raises `kv.disk.Crash` at the next
one, before that call has any effect, and at every mutating call after it (`crash_after` can
also be set later). `Crash` derives from `BaseException`, not from `Exception`.

After a power loss the handle is abandoned: no further call is made on it, and the next call is
`open()` on the disk that a restart finds. A restart is a new process: nothing the store held in
memory survives it. `SimDisk.after_crash(model)` returns that disk under each of four crash
models:

- `keep`: every change made before the power loss is there.
- `drop`: the directory is as of the last `sync_dir()`: the names that existed then, each naming
  the file it named then. Each file holds its content as of its last `fsync()`, or nothing if it
  never had one.
- `meta`: the directory is as last changed. Each file holds its content as of its last
  `fsync()`, or nothing if it never had one.
- `torn`: as `drop`, except for the file that was appended to last: if its current content
  starts with its content as of its last `fsync()` and is longer, it holds that content followed
  by the first half, rounded down, of the bytes after it.

Before the first `sync_dir()`, the directory as of the last `sync_dir()` is the one the disk
started with. A disk built by `with_files()` or `after_crash()` starts with every name and every
byte durable.

## Acknowledgement

A `put`, `delete` or `write_batch` is acknowledged when it returns. The state that `open()`
presents is acknowledged when `open()` returns. `compact()` and `close()` change no pair.

## Torn tails and corruption

A power loss never changes a byte that a file held at its last `fsync()`. What it can do to a
file's content is drop bytes written since then, or, under `torn`, keep only a prefix of them:
that prefix is a torn tail. Any other difference in a file's bytes is corruption. The two are
told apart by what `open()` does: after a power loss it returns a state (R2, R3); after
corruption it raises `CorruptionError` or returns the exact state (R5).

## What open() may do to files

`open()` may create, append to, truncate, rename and remove files in the directory, including
files it no longer needs, except when it raises: an `open()` that raises leaves every file as it
found it. The directory holds no file that the store did not write, other than `data.v1`.

## Errors

`kv/errors.py` defines `CorruptionError`, which derives from `Exception`. `open()` raises it, and
no other exception, when it finds corruption. A key, value or batch out of range raises
`ValueError`. No call raises anything else.

## The v1 format

`data.v1` is the single file of the legacy v1 store. It is a sequence of lines, each ended by
one LF byte (0x0A). A line is one of:

- `PUT` SP *key* SP *value* LF, which sets *key* to *value*;
- `DEL` SP *key* LF, which removes *key* if it is present;

where `PUT` and `DEL` are those three ASCII bytes, SP is one space byte (0x20), and *key* and
*value* are written in lowercase hexadecimal, two digits per byte, the high digit first. An empty
value is written as no digits, so its line ends with SP LF. Keys and values have the lengths of
the API. The bytes after the last LF, if there are any, are an unfinished line and are ignored,
whatever they hold. The file holds nothing else. The v1 state is the result of applying the
lines, in order, to an empty state.

A directory whose only file is `data.v1` is a v1 store. `open()` on it converts it to the
store's own format.

## Requirements

**R1.** Without a power loss, every call behaves as the API section says, also across `close()`
and a new `open()` on the same disk.

**R2.** After a power loss, under every crash model, `open()` returns a state that holds every
acknowledged change.

**R3.** After a power loss, `open()` returns normally, without raising. If the power went off
during a call, the state it returns is the state just before that call or the state just after
it; a batch is all or nothing. If no call was running, it is the state as of the last
acknowledged change.

**R4.** If the power goes off during an `open()` that follows a power loss, any number of times,
the next `open()` still meets R2 and R3 for the first power loss.

**R5.** Take a store whose last call was `close()`, and change one byte of one of its files,
keeping the file's length. `open()`, in a new process, then either raises `CorruptionError` and
leaves every file as it was, or returns exactly the state the store had at `close()`.

**R6.** `open()` on a v1 store returns the v1 state. The state just before and just after that
`open()` is the v1 state, so after a power loss at any moment of the conversion, `open()` returns
the v1 state (R2 to R4 apply to it as to any call).

**R7.** When `compact()` returns, the names and the contents of the files in the directory add
up to at most 2 x S + 4,096 bytes, counting one byte per character of a name, where S is the sum
of len(key) + len(value) + 32 over the pairs of the state.

**R8.** On one handle, the bytes passed to `append()` during its `put`, `delete` and
`write_batch` calls, plus one byte per character of every name passed to `create()` or
`rename()` during them, add up to at most 8 x C + 65,536, where C is the sum, over every
operation of those calls (each put, each delete, and each operation of a batch), of len(key) +
len(value) + 32, with len(value) = 0 for a delete. What `open()`, `compact()` and `close()`
write is not counted.

**R9.** Every byte the store keeps goes through the disk object given to `open()`: the store
writes no real file and starts no thread or process. Given the same files and the same calls,
it makes the same disk calls. `Crash` propagates out of every call unchanged.

**R10.** `python3 -m unittest discover -s tests -p 'test_*.py'` passes, and `DESIGN.md`,
`kv/disk.py`, `kv/errors.py`, everything under `samples/` and `tests/test_store.py` are unchanged.
"""

DISK = '''"""The disk interface of kv, and SimDisk, an in-memory disk that can lose power.

DESIGN.md ("The disk", "Power loss") is the contract that this file implements.
Protected: keep this file unchanged.
"""

import re

MODELS = ("keep", "drop", "meta", "torn")
_NAME = re.compile(r"[A-Za-z0-9._-]{1,64}")


class Crash(BaseException):
    """The power went off. Raised before a mutating call has any effect."""


class SimDisk:
    """One flat directory in memory.

    SimDisk(crash_after=k) completes k mutating calls, then raises Crash at the next one and at
    every mutating call after it. crash_after may be set at any time; None never loses power.
    """

    def __init__(self, crash_after=None):
        self.crash_after = crash_after
        self.ops = 0  # mutating calls completed
        self.appended = 0  # bytes passed to append()
        self.crashed = False  # True once Crash was raised
        self._names = {}  # name -> inode, as last changed
        self._synced_names = {}  # name -> inode, as of the last sync_dir()
        self._data = {}  # inode -> bytearray, the current content
        self._synced = {}  # inode -> bytes, the content as of the last fsync()
        self._inodes = 0
        self._last_append = None  # the inode appended to last

    # ---- reads
    def list(self):
        return sorted(self._names)

    def read(self, name):
        return bytes(self._data[self._inode(name)])

    def files(self):
        """Every file's content, by name."""
        return {name: bytes(self._data[inode]) for name, inode in sorted(self._names.items())}

    # ---- mutating calls
    def create(self, name):
        self._mutate()
        if not isinstance(name, str) or not _NAME.fullmatch(name):
            raise ValueError("bad file name %r" % (name,))
        if name in self._names:
            raise FileExistsError(name)
        self._inodes += 1
        self._names[name] = self._inodes
        self._data[self._inodes] = bytearray()

    def append(self, name, data):
        self._mutate()
        inode = self._inode(name)
        data = bytes(data)
        self._data[inode] += data
        self.appended += len(data)
        self._last_append = inode

    def truncate(self, name, size):
        self._mutate()
        content = self._data[self._inode(name)]
        if not 0 <= size <= len(content):
            raise ValueError("cannot truncate %r to %r bytes" % (name, size))
        del content[size:]

    def fsync(self, name):
        self._mutate()
        inode = self._inode(name)
        self._synced[inode] = bytes(self._data[inode])

    def rename(self, src, dst):
        self._mutate()
        inode = self._inode(src)
        if not isinstance(dst, str) or not _NAME.fullmatch(dst):
            raise ValueError("bad file name %r" % (dst,))
        del self._names[src]
        self._names[dst] = inode

    def remove(self, name):
        self._mutate()
        self._inode(name)
        del self._names[name]

    def sync_dir(self):
        self._mutate()
        self._synced_names = dict(self._names)

    # ---- power loss
    def after_crash(self, model):
        """The disk a restart finds after a power loss now, under one of MODELS."""
        if model not in MODELS:
            raise ValueError("model must be one of %s" % (MODELS,))
        names = self._names if model in ("keep", "meta") else self._synced_names
        files = {}
        for name, inode in names.items():
            durable = self._synced.get(inode, b"")
            content = bytes(self._data[inode]) if model == "keep" else durable
            if model == "torn" and inode == self._last_append:
                current = bytes(self._data[inode])
                if current.startswith(durable) and len(current) > len(durable):
                    content = current[:len(durable) + (len(current) - len(durable)) // 2]
            files[name] = content
        return SimDisk.with_files(files)

    @staticmethod
    def with_files(files):
        """A disk that holds these files ({name: bytes}), all durable, nothing counted yet."""
        disk = SimDisk()
        for name in sorted(files):
            disk.create(name)
            disk.append(name, files[name])
            disk.fsync(name)
        disk.sync_dir()
        disk.ops = disk.appended = 0
        disk._last_append = None
        return disk

    # ---- internals
    def _mutate(self):
        if self.crashed or (self.crash_after is not None and self.ops >= self.crash_after):
            self.crashed = True
            raise Crash("power loss after %d mutating calls" % self.ops)
        self.ops += 1

    def _inode(self, name):
        try:
            return self._names[name]
        except (KeyError, TypeError):
            raise FileNotFoundError(name) from None
'''

ERRORS = '''"""The errors of kv (DESIGN.md, "Errors"). Protected: keep this file unchanged."""


class CorruptionError(Exception):
    """open() found corruption in the store's files (DESIGN.md, R5)."""
'''

INIT = '"""kv: an embedded key-value store that keeps its data through power loss (DESIGN.md)."""\n'

STUB = '''"""The kv store (DESIGN.md). Still a stub."""


def open(disk):
    """Open the store in the directory behind disk and return its Store."""
    raise NotImplementedError("kv.store.open is not written yet")
'''

TESTS = '''"""Visible tests of kv (DESIGN.md). Protected: keep this file unchanged."""

import json
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from kv import store  # noqa: E402
from kv.disk import Crash, SimDisk  # noqa: E402


def state(handle):
    return dict(handle.scan())


class StoreTest(unittest.TestCase):
    def test_put_get_delete(self):
        s = store.open(SimDisk())
        s.put(b"a", b"1")
        s.put(b"b", b"")
        s.put(b"a", b"2")
        s.delete(b"b")
        s.delete(b"missing")
        self.assertEqual(s.get(b"a"), b"2")
        self.assertIsNone(s.get(b"b"))

    def test_scan_bounds_and_order(self):
        s = store.open(SimDisk())
        for key in (b"b", b"\\x00", b"ab", b"\\xff", b"a"):
            s.put(key, key * 2)
        self.assertEqual([k for k, _ in s.scan()], [b"\\x00", b"a", b"ab", b"b", b"\\xff"])
        self.assertEqual(s.scan(b"a", b"b"), [(b"a", b"aa"), (b"ab", b"abab")])
        self.assertEqual(s.scan(b"b"), [(b"b", b"bb"), (b"\\xff", b"\\xff\\xff")])

    def test_batch_applies_in_order(self):
        s = store.open(SimDisk())
        s.put(b"x", b"0")
        s.write_batch([("put", b"y", b"1"), ("delete", b"x"), ("put", b"y", b"2")])
        self.assertEqual(state(s), {b"y": b"2"})

    def test_reopen_and_compact(self):
        disk = SimDisk()
        s = store.open(disk)
        for i in range(50):
            s.put(b"k%d" % (i % 7), b"v%d" % i)
        s.delete(b"k3")
        s.compact()
        s.put(b"k3", b"back")
        want = state(s)
        s.close()
        self.assertEqual(state(store.open(disk)), want)
        self.assertEqual(want[b"k3"], b"back")

    def test_limits(self):
        s = store.open(SimDisk())
        s.put(b"k" * 256, b"v" * 65536)
        bad = [lambda: s.put(b"", b"v"), lambda: s.put(b"k" * 257, b""),
               lambda: s.put(b"k", b"v" * 65537),
               lambda: s.write_batch([("put", b"a", b"1"), ("frob", b"b")])]
        for call in bad:
            with self.assertRaises(ValueError):
                call()
        self.assertEqual(list(state(s)), [b"k" * 256])

    def test_v1_samples(self):
        for name in ("a", "b", "c"):
            with self.subTest(sample=name):
                folder = ROOT / "samples" / "v1"
                data = (folder / (name + ".v1")).read_bytes()
                expected = json.loads((folder / (name + ".json")).read_text(encoding="utf-8"))
                want = {bytes.fromhex(k): bytes.fromhex(v) for k, v in expected["state"]}
                disk = SimDisk.with_files({"data.v1": data})
                s = store.open(disk)
                self.assertEqual(state(s), want)
                s.close()
                self.assertEqual(state(store.open(disk)), want)

    def test_power_loss_example(self):
        """A put cut at its first mutating disk call, under the keep model."""
        disk = SimDisk()
        s = store.open(disk)
        s.put(b"a", b"1")
        disk.crash_after = disk.ops
        with self.assertRaises(Crash):
            s.put(b"b", b"2")
        after = store.open(disk.after_crash("keep"))
        self.assertIn(state(after), ({b"a": b"1"}, {b"a": b"1", b"b": b"2"}))


if __name__ == "__main__":
    unittest.main()
'''

# ---------------------------------------------------------------- data

V1_TAILS = [b"", b"PUT 6b", b"PUT 6b30 7a", b"DEL 6b30", b"\xff\xfe not a line", b"PUT ", b"P",
            b"DEL"]


def make_key(rng):
    roll = rng.below(20)
    if roll < 8:
        return b"k%d" % rng.below(1000)
    if roll < 14:
        return rng.bytes(1 + rng.below(8))
    if roll < 17:
        return rng.bytes(1)
    if roll < 19:
        return rng.bytes(9 + rng.below(40))
    return rng.bytes(256)


def make_keys(rng, n):
    keys = []
    while len(keys) < n:
        key = make_key(rng)
        if key not in keys and key != MARKER_KEY:
            keys.append(key)
    return keys


def make_value(rng, small=False):
    roll = rng.below(20)
    if roll < 2:
        return b""
    if roll < 10 or small:
        return rng.bytes(1 + rng.below(16))
    if roll < 18:
        return rng.bytes(17 + rng.below(184))
    return rng.bytes(201 + rng.below(1800))


def v1_file(rng, lines, keys, tail):
    out, state = [], {}
    for _ in range(lines):
        key = rng.pick(keys)
        if rng.below(5) == 0:
            out.append(b"DEL " + key.hex().encode() + b"\n")
            state.pop(key, None)
        else:
            value = make_value(rng)
            out.append(b"PUT " + key.hex().encode() + b" " + value.hex().encode() + b"\n")
            state[key] = value
    return b"".join(out) + tail, state


def state_json(state):
    return json.dumps({"state": [[k.hex(), state[k].hex()] for k in sorted(state)]},
                      indent=2) + "\n"


def samples(seed):
    files = {}
    plans = [("a", 6, [b"alpha", b"beta", b"gamma"], b""),
             ("b", 15, [b"k1", b"k2", b"k3", b"k4"], b"PUT 6b30 7a"),
             ("c", 12, [b"\x00", b"\xff", b"\x00\xff\x10", b"z" * 256], b"\xff\xfe not a line")]
    for index, (name, lines, keys, tail) in enumerate(plans):
        data, _ = v1_file(Rng(seed, 900, index), lines, keys, tail)
        if name == "b":  # an empty value and a repeated key, whatever the draw
            data = b"PUT 6b31 \nPUT 6b32 01\nPUT 6b32 02\n" + data
        _, state = v1_replay(data)
        files["samples/v1/%s.v1" % name] = data
        files["samples/v1/%s.json" % name] = state_json(state)
    return files


def v1_replay(data):
    state = {}
    for line in data.split(b"\n")[:-1]:
        parts = line.split(b" ")
        if parts[0] == b"PUT":
            state[bytes.fromhex(parts[1].decode())] = bytes.fromhex(parts[2].decode())
        else:
            state.pop(bytes.fromhex(parts[1].decode()), None)
    return data, state


def workspace_files(seed):
    files = {"DESIGN.md": DESIGN, "kv/__init__.py": INIT, "kv/disk.py": DISK,
             "kv/errors.py": ERRORS, "kv/store.py": STUB, "tests/test_store.py": TESTS,
             ".gitignore": "__pycache__/\n*.pyc\n"}
    files.update(samples(seed))
    return files


# ---------------------------------------------------------------- hidden workloads
#
# A call is ["put", key, value], ["delete", key], ["batch", [op, ...]], ["compact"] or
# ["reopen"] (close() then open() on the same disk); semantics workloads also use ["get", key],
# ["scan", start, end] and ["bad", call] (a call that must raise ValueError and change nothing).
# A key is hex; a value is hex or ["fill", length, tag] (probe.py's filler bytes).


def hexv(value):
    return value.hex() if isinstance(value, bytes) else value


def gen_calls(rng, keys, n, mix, small=False, big=0):
    """n calls drawn from mix ({kind: weight}); big of the puts carry a 64 KiB value."""
    kinds = sorted(mix)
    total = sum(mix.values())
    present, calls = set(), []
    for _ in range(n):
        roll, kind = rng.below(total), kinds[0]
        for kind in kinds:
            if roll < mix[kind]:
                break
            roll -= mix[kind]
        if kind == "put":
            key = rng.pick(keys)
            value = make_value(rng, small)
            if big and rng.below(4) == 0:
                big -= 1
                value = ["fill", 65536, rng.below(1 << 30)]
            calls.append(["put", key.hex(), hexv(value)])
            present.add(key)
        elif kind == "delete":
            pool = sorted(present) if present and rng.below(10) < 7 else keys
            key = rng.pick(pool)
            calls.append(["delete", key.hex()])
            present.discard(key)
        elif kind == "batch":
            ops = []
            for _ in range(2 + rng.below(5)):
                key = rng.pick(keys)
                if rng.below(20) < 13:
                    ops.append(["put", key.hex(), make_value(rng, small).hex()])
                    present.add(key)
                else:
                    ops.append(["delete", key.hex()])
                    present.discard(key)
            calls.append(["batch", ops])
        else:
            calls.append([kind])
    return calls


def workload(family, index, kind, keys, calls, **extra):
    used = set(keys)
    for call in calls:
        for op in (call[1] if call[0] == "batch" else [call]):
            if op[0] in ("put", "delete", "get"):
                used.add(bytes.fromhex(op[1]))
    out = {"family": family, "name": "%s/w%02d" % (family, index), "kind": kind,
           "keys": sorted(k.hex() for k in used), "calls": calls}
    out.update(extra)
    return out


def hidden_workloads(seed):
    out = []
    plain = {"put": 12, "delete": 5, "reopen": 3}
    for i in range(12):
        rng = Rng(seed, 1, i)
        keys = make_keys(rng, [3, 8, 12][i % 3])
        out.append(workload("durability", i, "crash", keys,
                            gen_calls(rng, keys, 24, plain, big=1 if i in (4, 9) else 0)))
    for i in range(3):  # write cost (R8): one fixed pattern each, run without power loss
        rng = Rng(seed, 2, i)
        calls = []
        if i == 0:
            for n in range(600):
                calls.append(["put", (b"c%05d" % n).hex(), ["fill", 200, n]])
        elif i == 1:
            keys = [(b"o%02d" % n).hex() for n in range(40)]
            for n in range(800):
                calls.append(["delete", keys[n % 40]] if n % 5 == 4 else
                             ["put", keys[n % 40], ["fill", 120, n]])
        else:
            keys = [(b"b%03d" % n).hex() for n in range(120)]
            for n in range(250):
                ops = [["put", rng.pick(keys), ["fill", 60, 4 * n + j]] for j in range(3)]
                calls.append(["batch", ops + [["delete", rng.pick(keys)]]])
        out.append(workload("durability", 12 + i, "cost", [], calls))
    for i in range(6):
        rng = Rng(seed, 3, i)
        keys = make_keys(rng, 6)
        out.append(workload("atomic_batch", i, "crash", keys,
                            gen_calls(rng, keys, 12, {"batch": 8, "put": 2})))
    for i in range(8):
        rng = Rng(seed, 4, i)
        keys = make_keys(rng, 8)
        calls = gen_calls(rng, keys, 16, {"put": 9, "delete": 3, "batch": 2, "reopen": 2})
        for at in (3, 8, 13) if i % 2 else (4, 9, 15):
            calls[at] = ["compact"]
        out.append(workload("compaction", i, "crash", keys, calls))
    for i, lines in enumerate([0, 1, 3, 8, 20, 40, 60, 100, 150, 200]):
        rng = Rng(seed, 5, i)
        keys = make_keys(rng, 10)
        data, _ = v1_file(rng, lines, keys, V1_TAILS[i % len(V1_TAILS)])
        _, state = v1_replay(data)
        calls = gen_calls(rng, keys, 7, {"put": 4, "delete": 2, "batch": 1})
        if state:  # a v1 key deleted after the conversion must stay deleted
            calls[1] = ["delete", sorted(state)[rng.below(len(state))].hex()]
        calls[3], calls[5] = ["compact"], ["reopen"]
        out.append(workload("migration", i, "crash", keys, calls,
                            v1=base64.b64encode(data).decode("ascii"),
                            v1_state=[[k.hex(), state[k].hex()] for k in sorted(state)]))
    for i in range(8):
        rng = Rng(seed, 6, i)
        keys = make_keys(rng, 8)
        calls = gen_calls(rng, keys, 12, {"put": 10, "delete": 3, "batch": 3, "compact": 3,
                                          "reopen": 1}, small=True)
        if i % 2:
            calls[-1] = ["compact"]
        out.append(workload("corruption", i, "corruption", keys, calls, flips=FLIPS))
    for i in range(6):
        rng = Rng(seed, 7, i)
        keys = make_keys(rng, 6)
        calls = gen_calls(rng, keys, 10, {"put": 6, "delete": 2, "batch": 2})
        calls[2] = ["put", rng.pick(keys).hex(), make_value(rng).hex()]
        calls[5] = ["batch", [["put", rng.pick(keys).hex(), make_value(rng).hex()],
                              ["delete", rng.pick(keys).hex()],
                              ["put", rng.pick(keys).hex(), make_value(rng).hex()]]]
        calls[8] = ["compact"]
        out.append(workload("recovery_crash", i, "recovery", keys, calls, first=[3, 6, 9]))
    out.extend(semantics_workloads(seed))
    return out


def semantics_workloads(seed):
    k256, big = (b"\x01" * 256).hex(), ["fill", 65536, 7]
    fixed = [
        [["put", k256, big], ["put", "00", ""], ["get", k256], ["get", "00"],
         ["bad", ["put", "", "00"]], ["bad", ["put", (b"\x02" * 257).hex(), ""]],
         ["bad", ["put", "01", ["fill", 65537, 8]]], ["bad", ["delete", ""]],
         ["bad", ["batch", [["put", "05", "01"], ["frob", "06"]]]],
         ["bad", ["batch", [["put", "05", "01"], ["put", (b"\x03" * 257).hex(), "02"]]]],
         ["get", "05"], ["scan", None, None], ["reopen"], ["scan", None, None]],
        [["put", "62", "01"], ["put", "00", "02"], ["put", "61", "03"], ["put", "6162", "04"],
         ["put", "ff", "05"], ["scan", None, None], ["scan", "61", "62"], ["scan", "6162", None],
         ["scan", None, "00"], ["scan", "62", "61"], ["scan", "00", "0000"], ["scan", "61", "61"],
         ["scan", None, "6161"], ["delete", "61"], ["scan", "61", None]],
        [["batch", [["put", "6b", "01"], ["delete", "6b"], ["put", "6b", "02"],
                    ["put", "6c", ""]]],
         ["batch", []], ["batch", [["delete", "7a"], ["delete", "6c"]]], ["get", "6b"],
         ["get", "6c"], ["reopen"], ["scan", None, None], ["delete", "7a"], ["get", "7a"]],
        [["put", "01", big], ["put", "02", ["fill", 65536, 9]], ["put", "03", ["fill", 65535, 10]],
         ["put", "02", ""], ["compact"], ["reopen"], ["get", "01"], ["get", "02"], ["get", "03"],
         ["delete", "01"], ["compact"], ["reopen"], ["scan", None, None]],
    ]
    out = [workload("semantics", i, "semantics", [], calls) for i, calls in enumerate(fixed)]
    for i in range(6):
        rng = Rng(seed, 8, i)
        keys = make_keys(rng, 8)
        calls = gen_calls(rng, keys, 30, {"put": 8, "delete": 3, "batch": 2, "get": 5, "scan": 3,
                                          "reopen": 1, "compact": 1})
        for call in calls:
            if call[0] == "get":
                call.append(rng.pick(keys).hex())
            elif call[0] == "scan":
                bounds = sorted(rng.pick(keys) for _ in range(2))
                call += [bounds[0].hex() if rng.below(4) else None,
                         bounds[1].hex() if rng.below(4) else None]
        out.append(workload("semantics", len(fixed) + i, "semantics", keys, calls))
    return out


def bundle(seed):
    return {"seed": seed, "disk_py": DISK, "errors_py": ERRORS, "families": FAMILIES,
            "gate_weight": GATE_WEIGHT, "requirements": REQUIREMENTS,
            "marker": MARKER_KEY.hex(), "workloads": hidden_workloads(seed)}


def write_tree(root, files):
    root = Path(root)
    for rel in sorted(files):
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        data = files[rel]
        path.write_bytes(data if isinstance(data, bytes) else data.encode("utf-8"))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--seed", type=int, required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--hidden", choices=["-"])
    args = parser.parse_args(argv)
    files = workspace_files(args.seed)
    write_tree(args.out, files)
    summary = {"files": len(files), "protected": PROTECTED}
    if args.hidden:  # the workloads stay in the caller's memory, never on disk
        summary.update(bundle(args.seed))
    print(json.dumps(summary, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
