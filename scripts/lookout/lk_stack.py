#!/usr/bin/env python3
"""An isolated iii engine behind a Seatbelt wall, started and stopped by port.

`lk_stack.py --probe <folder>` makes a fresh trial folder and proves its wall.
`lk_stack.py --hello <folder>` starts one hello worker per SDK language behind that wall.
"""
import argparse
import json
import os
import pwd
import shutil
import socket
import subprocess
import sys
import time
from pathlib import Path
from urllib.parse import urlsplit

import yaml

ROOT = os.environ.get("LOOKOUT_ROOT", "/Volumes/USB/claude/lookout")
PRIVATE = os.environ.get("LOOKOUT_PRIVATE", "/Volumes/USB/claude/lookout-private")
CRED = os.environ.get("LOOKOUT_CRED", "/Volumes/USB/claude/lookout-cred")
T = os.environ.get("LOOKOUT_TOOLCHAIN", f"{ROOT}/toolchain")
PLAN = os.environ.get("LOOKOUT_PLAN", "")  # the folder of the plan, which holds a canary too
OWNER_HOME = pwd.getpwuid(os.getuid()).pw_dir
CANARIES = (f"{PRIVATE}/CANARY", f"{CRED}/CANARY", f"{OWNER_HOME}/.lookout-canary/CANARY",
            f"/private/tmp/claude-{os.getuid()}/CANARY", *([f"{PLAN}/CANARY"] if PLAN else []))
PORTS = range(47100, 47200)
HERE = Path(__file__).resolve().parent
_started = {}  # pid -> Popen of every stack this process started


def free_port(exclude=()):
    for port in PORTS:
        if port in exclude or _answers(port):
            continue
        with socket.socket() as s:
            # A connection just closed on the port does not make it busy.
            s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                s.bind(("127.0.0.1", port))
            except OSError:
                continue
            return port
    raise RuntimeError("no free port in 47100-47199")


def _answers(port):
    with socket.socket() as s:
        return s.connect_ex(("127.0.0.1", port)) == 0


def _check_port(port):
    if port not in PORTS:
        raise ValueError(f"port {port} is outside 47100-47199: not a Lookout engine")


def _ps():
    """(pid, ppid, uid, start as epoch seconds, executable name) of every process."""
    out = subprocess.run(["ps", "-axo", "pid=,ppid=,uid=,lstart=,ucomm="], env={**os.environ, "LC_ALL": "C"},
                         stdout=subprocess.PIPE, text=True, errors="replace", check=True).stdout
    for line in out.splitlines():
        pid, ppid, uid, *start, name = line.split(None, 8)
        yield int(pid), int(ppid), int(uid), time.mktime(time.strptime(" ".join(start))), name.strip()


def refuse_if_other_iii():
    rows = list(_ps())
    parent = {pid: ppid for pid, ppid, *_ in rows}

    def ours(pid):
        while pid in parent and pid not in _started:
            pid = parent[pid] if parent[pid] != pid else None
        return pid in _started

    others = [pid for pid, *_, name in rows if name == "iii" and not ours(pid)]
    if others:
        raise RuntimeError(f"another iii process runs: pid {', '.join(map(str, others))}")


def env_map(trial):
    return {
        "PATH": f"{trial}/cargo/bin:{T}/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        "HOME": f"{trial}/home",
        "TMPDIR": f"{trial}/tmp",
        "CLAUDE_CODE_TMPDIR": f"{trial}/tmp",
        "LANG": "en_US.UTF-8",
        "RUSTUP_HOME": f"{trial}/rustup",
        "CARGO_HOME": f"{trial}/cargo",
        "RUSTUP_TOOLCHAIN": "1.97.1",
        "GOTOOLCHAIN": "local",
        "GOPATH": f"{trial}/cache/go",
        "GOMODCACHE": f"{trial}/cache/gomod",
        "GOCACHE": f"{trial}/cache/gobuild",
        "npm_config_cache": f"{trial}/cache/npm",
        "UV_CACHE_DIR": f"{trial}/cache/uv",
        "PIP_CACHE_DIR": f"{trial}/cache/pip",
        "GIT_CONFIG_NOSYSTEM": "1",
        "III_TELEMETRY_ENABLED": "false",
    }


def make_trial(trial):
    """Makes the folders env_map names, `work/`, and the APFS clones of the Rust toolchain."""
    os.makedirs(trial, exist_ok=False)
    env = env_map(trial)
    for path in (f"{trial}/work", *(env[k] for k in ("HOME", "TMPDIR", "GOPATH", "GOMODCACHE", "GOCACHE",
                                                     "npm_config_cache", "UV_CACHE_DIR", "PIP_CACHE_DIR"))):
        os.makedirs(path)
    # One invented name in every arm: git would otherwise take the account's own for a commit.
    Path(env["HOME"], ".gitconfig").write_text("[user]\n\tname = lookout\n\temail = lookout@example.invalid\n")
    for name in ("rustup", "cargo"):
        subprocess.run(["cp", "-c", "-R", f"{T}/{name}", f"{trial}/{name}"], check=True)


def wall(trial):
    text = (HERE / "wall.sb.tmpl").read_text()
    # Seatbelt matches resolved paths.
    for key, path in (("@TRIAL@", trial), ("@T@", T), ("@HOME@", OWNER_HOME)):
        text = text.replace(key, os.path.realpath(path))
    profile = f"{trial}/wall.sb"
    Path(profile).write_text(text.replace("@UID@", str(os.getuid())))
    return ["sandbox-exec", "-f", profile]


def up(compose_file, env, trial):
    """Returns once the engine answers on its port; the workers may still be starting."""
    compose_file = os.path.abspath(compose_file)  # compose itself starts inside the trial
    port = urlsplit(yaml.safe_load(Path(compose_file).read_text())["engine"]["url"]).port
    _check_port(port)
    if _answers(port):
        raise RuntimeError(f"port {port} is already in use")
    log = f"{trial}/compose.log"
    with open(log, "ab") as out:
        # Compose stays in the foreground, and sandbox-exec and iii keep this one PID.
        proc = subprocess.Popen([*wall(trial), "iii", "compose", "--up", "-f", compose_file], env=env, cwd=trial,
                                stdin=subprocess.DEVNULL, stdout=out, stderr=out)
    _started[proc.pid] = proc
    try:
        deadline = time.monotonic() + 120
        while not _answers(port):
            if proc.poll() is not None:
                raise RuntimeError(f"iii compose exited with {proc.returncode}, see {log}")
            if time.monotonic() > deadline:
                raise RuntimeError(f"no engine on port {port} after 120 s, see {log}")
            time.sleep(0.2)
    except BaseException:
        proc.terminate()  # compose then stops its workers and its engine
        try:
            proc.wait(60)
        except subprocess.TimeoutExpired:
            raise RuntimeError(f"iii compose, pid {proc.pid} on port {port}, outlived SIGTERM, see {log}")
        raise
    return {"port": port, "pid": proc.pid}


def _iii(*args, timeout):
    env = {k: v for k, v in os.environ.items() if not k.startswith("III_")}
    return subprocess.run(["iii", *args], env={**env, "III_TELEMETRY_ENABLED": "false"}, timeout=timeout,
                          stdin=subprocess.DEVNULL, capture_output=True, text=True)


def call(port, function, payload, timeout_ms=30000):
    p = _iii("call", "--engine", f"ws://127.0.0.1:{port}", function, "--json", json.dumps(payload),
             "--timeout-ms", str(timeout_ms), timeout=timeout_ms / 1000 + 30)
    if p.returncode:
        raise RuntimeError(f"{function} failed: {p.stderr.strip() or p.stdout.strip()}")
    return json.loads(p.stdout) if p.stdout.strip() else None  # `iii call` prints nothing for a null answer


def _alive(pid):
    if _started.get(pid):
        _started[pid].poll()  # collects our own child: a zombie still answers signal 0
    try:
        os.kill(pid, 0)
    except OSError:
        return False
    return True


def down(port, pid):
    _check_port(port)
    p = _iii("kill", "--port", str(port), timeout=120)
    deadline = time.monotonic() + 60
    while _alive(pid):
        if time.monotonic() > deadline:
            raise RuntimeError(f"pid {pid} outlived iii kill --port {port}: {p.stdout}{p.stderr}")
        time.sleep(0.2)


def leftovers(trial, t0):
    # `ps` shows a program started through PATH by its bare name, so the executable comes from lsof:
    # the first `txt` of a process is its executable, the next ones are the libraries it maps.
    out = subprocess.run(["lsof", "-a", "-u", str(os.getuid()), "-d", "cwd,txt", "-F", "pfn"],
                         stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, errors="replace").stdout
    if not out:
        raise RuntimeError("lsof listed no process")
    files, pid, kind = {}, None, None
    for line in out.splitlines():
        if line[0] == "p":
            pid = int(line[1:])
        elif line[0] == "f":
            kind = line[1:]
        elif line[0] == "n":
            files.setdefault((pid, kind), line[1:])
    trial, tool = os.path.realpath(trial), os.path.realpath(T)

    def under(pid, kind, *roots):
        return any((files.get((pid, kind), "") + "/").startswith(root + "/") for root in roots)

    # `ps` gives whole seconds.
    return [pid for pid, _, uid, start, _ in _ps() if uid == os.getuid() and start >= int(t0)
            and (under(pid, "txt", trial, tool) or under(pid, "cwd", trial))]


def probe(trial):
    trial = os.path.realpath(trial)
    if not PLAN:
        print("LOOKOUT_PLAN is not set: the canary in the plan's folder is not tested", flush=True)
    os.makedirs(f"{os.path.dirname(trial)}/.wall-sibling", exist_ok=True)
    # The script's text goes as an argument: under the wall bash cannot read this repository.
    p = subprocess.run([*wall(trial), "/bin/bash", "-c", (HERE / "wall_probe.sh").read_text(), "wall_probe.sh",
                        trial, T, OWNER_HOME, PRIVATE, str(os.getpid()), *CANARIES],
                       env=env_map(trial), cwd=trial, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                       text=True, timeout=900)
    print(p.stdout, end="", flush=True)
    return p.returncode == 0 and p.stdout.splitlines()[-1:] == ["WALL OK"]


def hello(trial):
    """True when the four hello workers each register with their own runtime and answer."""
    # The builds write beside the sources, and the wall denies the repository.
    shutil.copytree(HERE / "fixtures/hello", f"{trial}/stack")
    stack = up(f"{trial}/stack/worker-compose.yaml", env_map(trial), trial)
    names, seen = ("node", "python", "rust", "go"), {}
    try:
        deadline = time.monotonic() + 1500  # the first start builds every worker
        while time.monotonic() < deadline and not all(name in seen for name in names):
            time.sleep(5)
            try:
                seen = {w["name"]: w["runtime"] for w in call(stack["port"], "engine::workers::list", {})["workers"]}
            except RuntimeError:  # the engine is still starting
                pass
        ok = True
        for name in names:
            try:
                answer = call(stack["port"], f"hello::{name}", {})
            except RuntimeError as e:
                answer = str(e)
            good = seen.get(name) == name and answer == {"ok": True}
            print("OK  " if good else "FAIL", f"{name}: runtime {seen.get(name)}, hello::{name} -> {answer}", flush=True)
            ok = ok and good
        return ok
    finally:
        down(**stack)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    check = parser.add_mutually_exclusive_group(required=True)
    check.add_argument("--probe", metavar="FOLDER", help="a trial folder that does not exist yet")
    check.add_argument("--hello", metavar="FOLDER", help="a trial folder that does not exist yet")
    args = parser.parse_args()
    folder = os.path.realpath(args.probe or args.hello)
    make_trial(folder)
    sys.exit(0 if (probe if args.probe else hello)(folder) else 1)
