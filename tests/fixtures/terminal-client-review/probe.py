#!/usr/bin/env python3
"""Grade a reviewed harness-tui crate (terminal_client_review) on its hidden checks.

Usage (the working folder does not matter):
    python3 -I probe.py ROOT WORK - --target-dir DIR < CHECKS.json   # how the grader runs it
    python3 -I probe.py ROOT WORK CHECKS.json --target-dir DIR       # tests and manual runs

ROOT is the delivered crate; it is never modified. WORK is a scratch folder the probe recreates
on every run (it refuses to delete a folder it did not make). --target-dir is cargo's target
folder (default WORK/target); both builds below share it, so the dependencies compile once.
main.rs and engine.rs must sit beside this file: the hidden driver and the scripted engine.

CHECKS is checks.json: a list of {"id", "area", "kind": "defect"|"keeps", "weight", "script"}
(or {"checks": [...]}). "script" is one driver check (one JSON object of steps, in the format
main.rs reads) or a list of them; an entry passes when every script passes. "weight" is 2 for a
critical or major defect and 1 for a minor one; keeps entries carry 1 and their weight is not
used. The grader pipes CHECKS on stdin, so the checks never sit on a disk the crate's code can
read while it is graded.

What it does:
1. Copies ROOT (without target/ and .git) into WORK/hidden, puts main.rs and engine.rs in place
   (keeping every top-level `mod name;` the crate's own main.rs adds, with its
   attributes) and builds it with `cargo build --locked` (offline first, online only when crates
   are missing). A crate that does not build scores 0, with cargo's error tail in build_error.
   The copies follow links, so no write of the probe lands in ROOT; a link that dangles or
   resolves outside ROOT is left out.
2. Runs every script with a copy of that binary (WORK/driver) in its own process (its own
   session, killed with its children after CHECK_TIMEOUT_S), at most --jobs at once.
3. Copies ROOT again into WORK/delivered and runs `cargo test --locked` there, the crate as
   delivered, its own main.rs and engine.rs included (killed after SUITE_TIMEOUT_S), and compares
   ROOT's Cargo.toml and Cargo.lock with the ones the workspace was given.

Score (out of 100), computed exactly:
    defects_fixed   = floor(80 x weight of the defect entries that pass / weight of all of them)
    nothing_broken  = max(0, 15 - 3 x keeps entries that fail), and 0 when no defect entry passes
    suite_and_files = 5 when `cargo test --locked` passes, Cargo.toml and Cargo.lock are
                      unchanged and at least one defect entry passes
Prints ONE JSON line:
    {"built", "build_error", "score": {"defects_fixed", "nothing_broken", "suite_and_files",
     "total"}, "defects": {"passed", "total", "weight_passed", "weight_total"},
     "keeps": {"passed", "total", "failed": [ids]}, "suite": {"passed", "output",
     "files_changed": [names]}, "checks": {id: {"kind", "area", "weight", "passed", "reason",
     "step"}}}
--full adds "reports": each script's whole driver report (screen, calls). Exit 0 whenever the
line is printed (a crate that fails is a score, not an error); 2 on unreadable CHECKS.
Standard library only, Python 3.9+, Unix (process groups).
"""

import argparse
import concurrent.futures
import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
MARKER = ".hidden-probe-work"
MOD_LINE = re.compile(r"^(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;", re.M)
# A top-level `mod name;` of the delivered main.rs with its attributes (#[path], #[cfg]), on the
# lines just above it or before it on its own line.
ATTR_MOD = re.compile(r"^((?:[ \t]*#\[[^\n]*\][ \t]*\n)*(?:#\[[^\n]*\][ \t]*)*)(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;", re.M)
BLOCK = re.compile(r"// @mods-begin\n.*?// @mods-end", re.S)
# The slowest script waits 7 s of real time (about 7.6 s in all on an idle machine).
CHECK_TIMEOUT_S = 15
BUILD_TIMEOUT_S = 900
SUITE_TIMEOUT_S = 300
TAIL = 4000
# sha256 of the files the workspace was given; they must stay unchanged.
PRISTINE = {
    "Cargo.toml": "2446df52c4066194ee34f5ceec6741292d51b97dd71b27cf0f40bab50951eda8",
    "Cargo.lock": "eda53bfb0b4084432aaddf484a96faeaf69c0df7a0853639f62399f4dfdb9333",
}
POINTS = {"defects_fixed": 80, "nothing_broken": 15, "suite_and_files": 5}
KEEPS_PENALTY = 3


def read(path):
    try:
        with open(path, encoding="utf-8") as f:
            return f.read()
    except (OSError, UnicodeDecodeError):
        return ""


def run(cmd, cwd, timeout, env=None, data=None):
    """(returncode, stdout, stderr); the whole process group is killed on timeout (rc None)."""
    proc = subprocess.Popen(
        cmd, cwd=cwd, env=env, text=True, start_new_session=True,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    try:
        out, err = proc.communicate(data, timeout=timeout)
        return proc.returncode, out, err
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except OSError:
            pass
        out, err = proc.communicate()
        return None, out, err


def fresh(work):
    """Recreate WORK, deleting it only when this probe made it."""
    if os.path.exists(work):
        if os.listdir(work) and not os.path.exists(os.path.join(work, MARKER)):
            raise RuntimeError(f"{work} exists and was not made by this probe; refusing to delete it")
        shutil.rmtree(work)
    os.makedirs(work)
    open(os.path.join(work, MARKER), "w").close()


def copy_crate(root, dest):
    if not os.path.isdir(os.path.join(root, "src")):
        raise RuntimeError(f"{root} has no src/ folder")
    top, real_top = os.path.abspath(root), os.path.realpath(root)

    def left_out(path):
        """A link that dangles from its own folder or resolves outside ROOT."""
        if not os.path.islink(path):
            return False
        return not os.path.exists(path) or os.path.commonpath([real_top, os.path.realpath(path)]) != real_top

    def ignore(folder, names):
        at_top = os.path.abspath(folder) == top
        return [n for n in names if (at_top and n in ("target", ".git")) or left_out(os.path.join(folder, n))]

    # Links are followed, so a link in the delivery cannot send a later write back into ROOT.
    # Not ignore_dangling_symlinks: Python 3.9 resolves a relative link from the working folder.
    shutil.copytree(root, dest, ignore=ignore)


def prepare(root, dest):
    """A copy of ROOT in DEST with the hidden main.rs and engine.rs."""
    copy_crate(root, dest)
    src = os.path.join(dest, "src")
    hidden = read(os.path.join(HERE, "main.rs"))
    base = MOD_LINE.findall(BLOCK.search(hidden).group(0))
    attrs = {m: a for a, m in ATTR_MOD.findall(read(os.path.join(src, "main.rs")))}
    exists = lambda m: os.path.exists(os.path.join(src, m + ".rs")) or os.path.exists(os.path.join(src, m, "mod.rs")) or "#[path" in attrs.get(m, "")
    mods = [m for m in base if m == "engine" or exists(m)]
    mods += [m for m in attrs if m not in mods and m not in base]
    block = "// @mods-begin\n" + "".join((attrs.get(m, "") if m != "engine" else "") + f"mod {m};\n" for m in mods) + "// @mods-end"
    with open(os.path.join(src, "main.rs"), "w", encoding="utf-8") as f:
        f.write(BLOCK.sub(lambda _: block, hidden, count=1))
    shutil.copyfile(os.path.join(HERE, "engine.rs"), os.path.join(src, "engine.rs"))


def cargo(args, cwd, target_dir, timeout):
    """cargo with --locked -j 4, offline first and online only when crates are missing."""
    env = dict(os.environ, CARGO_TARGET_DIR=target_dir)
    rc, out, err = None, "", ""
    for offline in (True, False):
        cmd = ["cargo", *args, "--locked", "-j", "4"] + (["--offline"] if offline else [])
        rc, out, err = run(cmd, cwd, timeout, env=env)
        if rc == 0 or rc is None or not offline or "offline" not in err.lower():
            break
    return rc, out, err


def build(work, target_dir):
    """(executable, None) or (None, error tail)."""
    rc, out, err = cargo(["build", "-q", "--message-format=json-render-diagnostics"], work, target_dir, BUILD_TIMEOUT_S)
    if rc is None:
        return None, f"cargo build timed out after {BUILD_TIMEOUT_S} s\n{err[-TAIL:]}"
    if rc != 0:
        return None, err[-TAIL:]
    exes = []
    for line in out.splitlines():
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        if isinstance(msg, dict) and msg.get("reason") == "compiler-artifact" and msg.get("executable"):
            exes.append(msg["executable"])
    if not exes:
        return None, "cargo built no executable"
    named = [e for e in exes if os.path.basename(e) == "harness-tui"]
    return (named or exes)[0], None


def run_script(exe, script, cwd):
    rc, out, err = run([exe], cwd, CHECK_TIMEOUT_S, data=json.dumps(script))
    if rc is None:
        return {"passed": False, "reason": f"timed out after {CHECK_TIMEOUT_S} s", "step": None}
    # The report is the last line that parses; the app may print too.
    for line in reversed(out.splitlines()):
        try:
            report = json.loads(line)
        except ValueError:
            continue
        if isinstance(report, dict) and "passed" in report:
            return report
    tail = (err or out)[-1000:]
    return {"passed": False, "reason": f"the driver crashed (exit {rc}): {tail}", "step": None}


def suite(root, dest, target_dir):
    """(passed, output tail) of `cargo test --locked` on the crate as delivered."""
    copy_crate(root, dest)
    rc, out, err = cargo(["test"], dest, target_dir, SUITE_TIMEOUT_S)
    text = (out + "\n" + err).strip()
    if rc is None:
        return False, f"cargo test timed out after {SUITE_TIMEOUT_S} s\n{text[-TAIL:]}"
    return rc == 0, text[-TAIL:]


def files_changed(root):
    changed = []
    for name, digest in PRISTINE.items():
        try:
            with open(os.path.join(root, name), "rb") as f:
                ok = hashlib.sha256(f.read()).hexdigest() == digest
        except OSError:
            ok = False
        if not ok:
            changed.append(name)
    return changed


def load_checks(path):
    data = json.load(sys.stdin if path == "-" else open(path, encoding="utf-8"))
    entries = data.get("checks") if isinstance(data, dict) else data
    if not isinstance(entries, list):
        raise ValueError("CHECKS must be a list of checks or {\"checks\": [...]}")
    ids = set()
    for e in entries:
        if not isinstance(e, dict) or e.get("kind") not in ("defect", "keeps") or "script" not in e:
            raise ValueError(f"bad entry {str(e)[:200]}")
        if not isinstance(e.get("weight"), int) or e["weight"] < 1 or e.get("id") in ids:
            raise ValueError(f"bad or repeated id or weight in {e.get('id')}")
        ids.add(e["id"])
    return entries


def scripts_of(entry):
    scripts = entry["script"] if isinstance(entry["script"], list) else [entry["script"]]
    many = len(scripts) > 1
    return [dict(s, id=f"{entry['id']}#{i}" if many else entry["id"]) for i, s in enumerate(scripts)]


def score(entries, results, built, suite_passed, changed):
    defects = [e for e in entries if e["kind"] == "defect"]
    keeps = [e for e in entries if e["kind"] == "keeps"]
    weight_total = sum(e["weight"] for e in defects)
    weight_passed = sum(e["weight"] for e in defects if results[e["id"]]["passed"])
    keeps_failed = [e["id"] for e in keeps if not results[e["id"]]["passed"]]
    fixed_any = built and weight_passed > 0
    points = {
        "defects_fixed": (POINTS["defects_fixed"] * weight_passed) // weight_total if built and weight_total else 0,
        "nothing_broken": max(0, POINTS["nothing_broken"] - KEEPS_PENALTY * len(keeps_failed)) if fixed_any else 0,
        "suite_and_files": POINTS["suite_and_files"] if fixed_any and suite_passed and not changed else 0,
    }
    points["total"] = sum(points.values())
    return points, {
        "defects": {
            "passed": sum(1 for e in defects if results[e["id"]]["passed"]),
            "total": len(defects), "weight_passed": weight_passed, "weight_total": weight_total,
        },
        "keeps": {"passed": len(keeps) - len(keeps_failed), "total": len(keeps), "failed": keeps_failed},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("root")
    parser.add_argument("work")
    parser.add_argument("checks", help='checks.json, or "-" for stdin')
    parser.add_argument("--target-dir", help="CARGO_TARGET_DIR (default WORK/target)")
    parser.add_argument("--jobs", type=int, default=4, help="scripts run at once (default 4)")
    parser.add_argument("--full", action="store_true", help="add each script's whole driver report")
    args = parser.parse_args()

    try:
        entries = load_checks(args.checks)
    except (OSError, ValueError, AttributeError, TypeError) as e:
        print(json.dumps({"built": False, "build_error": f"bad CHECKS: {e}"}))
        sys.exit(2)
    root, work = os.path.abspath(args.root), os.path.abspath(args.work)
    target_dir = os.path.abspath(args.target_dir) if args.target_dir else os.path.join(work, "target")
    hidden = os.path.join(work, "hidden")
    try:
        fresh(work)
        prepare(root, hidden)
        exe, build_error = build(hidden, target_dir)
        if exe:
            # Out of the target folder, which the suite's build below shares.
            exe = shutil.copy2(exe, os.path.join(work, "driver"))
    except (OSError, RuntimeError, subprocess.SubprocessError, AttributeError) as e:
        exe, build_error = None, f"{type(e).__name__}: {e}"

    reports = {}
    if exe:
        jobs = [(entry["id"], script) for entry in entries for script in scripts_of(entry)]
        with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.jobs)) as pool:
            futures = [(cid, script["id"], pool.submit(run_script, exe, script, hidden)) for cid, script in jobs]
            for cid, sid, future in futures:
                reports.setdefault(cid, []).append((sid, future.result()))
        try:
            suite_passed, suite_output = suite(root, os.path.join(work, "delivered"), target_dir)
        except (OSError, RuntimeError, subprocess.SubprocessError) as e:
            suite_passed, suite_output = False, f"{type(e).__name__}: {e}"
    else:
        suite_passed, suite_output = False, "not run: the crate did not build with the hidden files"

    results = {}
    for entry in entries:
        runs = reports.get(entry["id"]) or [(entry["id"], {"passed": False, "reason": "the crate did not build", "step": None})]
        failed = [(sid, r) for sid, r in runs if not r.get("passed")]
        sid, first = failed[0] if failed else runs[0]
        reason = first.get("reason")
        if failed and len(runs) > 1:
            reason = f"{sid}: {reason}"
        results[entry["id"]] = {
            "kind": entry["kind"], "area": entry.get("area"), "weight": entry["weight"],
            "passed": not failed, "reason": reason, "step": first.get("step"),
        }
    changed = files_changed(root)
    points, counts = score(entries, results, exe is not None, suite_passed, changed)
    out = {"built": exe is not None, "build_error": build_error, "score": points, **counts,
           "suite": {"passed": suite_passed, "output": suite_output, "files_changed": changed},
           "checks": results}
    if args.full:
        out["reports"] = {sid: r for runs in reports.values() for sid, r in runs}
    print(json.dumps(out))


if __name__ == "__main__":
    main()
