#!/usr/bin/env python3
"""An isolated iii engine behind a Seatbelt wall, started and stopped by port.

With LOOKOUT_ISOLATION=user:<uid> the wall is that second user instead, for a grader that is root on Linux.
`lk_stack.py --probe <folder>` makes a fresh trial folder and proves its wall.
`lk_stack.py --hello <folder>` starts one hello worker per SDK language behind that wall.
"""
import argparse
import contextlib
import json
import os
import pwd
import re
import shutil
import signal
import socket
import stat
import struct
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
PROC = "/proc"
STOP_ROUNDS = 20
HERE = Path(__file__).resolve().parent
# macOS mktemp takes the user's temporary folder, which the wall denies, unless it is given a place.
# A template that is not -t's keeps its place.
MKTEMP = ('#!/bin/sh\n'
          'case " $*" in *" -t"*|*" -"[dqu]t*|*" -"[dqu][dqu]t*) ;; *XXX*) exec /usr/bin/mktemp "$@";; esac\n'
          'exec /usr/bin/mktemp -p "$TMPDIR" "$@"\n')


def _apple():
    """The folders of Apple's clang and git, and the SDK. /usr/bin holds shims of them that keep a cache in the
    user's temporary folder: behind the wall each call would wait two seconds and print two errors."""
    if not shutil.which("xcrun"):  # not a Mac: no shim to step around
        return [], ""

    def find(*args):
        p = subprocess.run(["xcrun", *args], capture_output=True, text=True)
        if p.returncode:  # no developer tools, or a licence not accepted
            raise RuntimeError(f"xcrun {' '.join(args)} failed: {p.stderr.strip()}")
        return p.stdout.strip()
    return [os.path.dirname(find("-f", tool)) for tool in ("clang", "git")], find("--show-sdk-path")


APPLE_BIN, SDK = _apple()
_started = {}  # pid -> Popen of every stack this process started


def isolation():
    """The uid that LOOKOUT_ISOLATION=user:<uid> names, or None without the variable."""
    value = os.environ.get("LOOKOUT_ISOLATION")
    if value is None:
        return None
    match = re.fullmatch(r"user:([1-9][0-9]*)", value)
    if not match:
        raise ValueError(f"LOOKOUT_ISOLATION is {value!r}, not user:<uid> with a uid above 0")
    return int(match[1])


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


def first_port():
    """The port of the one Lookout stack that may run: each stops the later processes of the shared toolchain."""
    port = free_port()
    if port != PORTS[0]:
        raise RuntimeError(f"another Lookout stack runs: port {PORTS[0]} is in use")
    return port


def _answers(port):
    with socket.socket() as s:
        # Closed with no wait. On Linux these ports are among the ones a connection leaves from, and one closed
        # the usual way holds the port it left from for a minute: the next stack would find its own port taken.
        s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
        # For the same reason a connection may reach itself there, which is no listener.
        return s.connect_ex(("127.0.0.1", port)) == 0 and s.getsockname() != s.getpeername()


def _check_port(port):
    if port not in PORTS:
        raise ValueError(f"port {port} is outside 47100-47199: not a Lookout engine")


def _ps():
    """(pid, uid, start as epoch seconds) of every process."""
    out = subprocess.run(["ps", "-axo", "pid=,uid=,lstart="], env={**os.environ, "LC_ALL": "C"},
                         stdout=subprocess.PIPE, text=True, errors="replace", check=True).stdout
    for line in out.splitlines():
        pid, uid, *start = line.split()
        yield int(pid), int(uid), time.mktime(time.strptime(" ".join(start)))


def env_map(trial):
    env = {
        "PATH": ":".join((f"{trial}/bin", f"{trial}/cargo/bin", f"{T}/bin", *APPLE_BIN,
                          "/usr/bin", "/bin", "/usr/sbin", "/sbin")),
        "SDKROOT": SDK,  # Apple's clang asks the shim for it otherwise
        "CLANG_MODULE_CACHE_PATH": f"{trial}/cache/clang",  # in the user's cache folder otherwise
        "HOME": f"{trial}/home",
        "TMPDIR": f"{trial}/tmp",
        "CLAUDE_CODE_TMPDIR": f"{trial}/tmp",
        "TMPPREFIX": f"{trial}/tmp/zsh",  # zsh keeps a here-document there, and in /tmp without it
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
    if isolation():  # the image's own tools, as the agent built with them
        iii = shutil.which("iii")
        if not iii:
            raise RuntimeError("iii is not on the grader's PATH")
        for name in ("SDKROOT", "RUSTUP_TOOLCHAIN", "GOTOOLCHAIN", "RUSTUP_HOME", "CARGO_HOME"):
            del env[name]
        env.update({name: os.environ[name] for name in ("RUSTUP_HOME", "CARGO_HOME") if os.environ.get(name)})
        # The image's PATH has folders any user can write, so a grader that is root keeps it out of its own.
        path = os.environ.get("LOOKOUT_DELIVERY_PATH") or os.environ["PATH"]
        env.update(PATH=f"{trial}/bin:{os.path.dirname(iii)}:{path}", PIP_BREAK_SYSTEM_PACKAGES="1")
    return env


def make_trial(trial, extra=()):
    """Makes the folders env_map names, `work/`, the APFS clones of the Rust toolchain, and the wall's profile."""
    os.makedirs(trial, exist_ok=False)
    env = env_map(trial)
    for path in (f"{trial}/work", f"{trial}/bin", *(env[k] for k in (
            "HOME", "TMPDIR", "CLANG_MODULE_CACHE_PATH", "GOPATH", "GOMODCACHE", "GOCACHE", "npm_config_cache",
            "UV_CACHE_DIR", "PIP_CACHE_DIR"))):
        os.makedirs(path)
    Path(trial, "bin/mktemp").write_text(MKTEMP)
    os.chmod(f"{trial}/bin/mktemp", 0o755)
    # A login shell puts the system's folders first (path_helper).
    for name in (".zprofile", ".profile"):
        Path(env["HOME"], name).write_text(f'export PATH="{env["PATH"]}:$PATH"\n')
    # One invented name in every arm: git would otherwise take the account's own for a commit.
    Path(env["HOME"], ".gitconfig").write_text("[user]\n\tname = lookout\n\temail = lookout@example.invalid\n")
    for name in () if isolation() else ("rustup", "cargo"):
        subprocess.run(["cp", "-c", "-R", f"{T}/{name}", f"{trial}/{name}"], check=True)
    wall(trial, extra)  # before anything else enters the folder: a later call trusts the profile it finds


def listeners():
    """The local TCP ports some process listens on; lsof does not show those of other users, root's included."""
    p = subprocess.run(["lsof", "-nP", "-iTCP", "-sTCP:LISTEN"], capture_output=True, text=True, errors="replace")
    if p.returncode == 1 and not p.stdout and not p.stderr:  # nothing listens
        return []
    ports = [re.search(r":(\d+) \(LISTEN\)$", line) for line in p.stdout.splitlines()[1:]]
    if p.returncode or not ports or None in ports:
        raise RuntimeError(f"lsof did not list the listening ports: exit {p.returncode}, {p.stderr.strip()}")
    return sorted({int(port[1]) for port in ports})


def wall(trial, extra=()):
    """The command that runs a program behind the trial's wall, whose profile the first call makes.

    The profile denies the ports that listen at that call, and those of `extra`.
    With LOOKOUT_ISOLATION the wall is the other user: no profile, and no port denied."""
    uid = isolation()
    if uid:
        return ["/usr/bin/setpriv", "--reuid", str(uid), "--regid", str(uid), "--clear-groups"]
    profile = f"{trial}/wall.sb"
    # By its full path, found in the runner's own PATH: the trial's PATH starts in folders the agent writes.
    command = [shutil.which("sandbox-exec") or "/usr/bin/sandbox-exec", "-f", profile]
    if os.path.exists(profile):  # a second reading would fence the trial's own ports
        return command
    text = (HERE / "wall.sb.tmpl").read_text()
    # Seatbelt matches resolved paths.
    for key, path in (("@TRIAL@", trial), ("@T@", T), ("@HOME@", OWNER_HOME)):
        text = text.replace(key, os.path.realpath(path))
    # "localhost" misses ::ffff:<LAN address>, and `ip6` in place of `tcp6` lets IPv4 through again.
    fence = "".join(f'(deny network-outbound (remote ip "localhost:{port}"))\n'
                    f'(deny network-outbound (remote tcp6 "*:{port}"))\n' for port in sorted({*listeners(), *extra}))
    Path(profile).write_text(text + fence)
    return command


def fence(trial):
    """The ports the trial's profile denies."""
    return [int(port) for port in re.findall(r'\(remote ip "localhost:(\d+)"\)', Path(trial, "wall.sb").read_text())]


def up(compose_file, env, trial):
    """Returns once the engine answers on its port; the workers may still be starting."""
    compose_file = os.path.abspath(compose_file)  # compose itself starts inside the trial
    port = urlsplit(yaml.safe_load(Path(compose_file).read_text())["engine"]["url"]).port
    _check_port(port)
    if _answers(port):
        raise RuntimeError(f"port {port} is already in use")
    log = f"{trial}/compose.log"
    uid = isolation()
    with open(log, "ab") as out:
        if uid:
            os.chmod(os.path.dirname(os.path.abspath(trial)), 0o711)  # to pass through, not to list
            # -h and -P: a link is changed itself, never its target.
            subprocess.run(["chown", "-R", "-h", "-P", f"{uid}:{uid}", trial], check=True)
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
    if isolation():
        stop_all()
        return
    p = _iii("kill", "--port", str(port), timeout=120)
    deadline = time.monotonic() + 60
    while _alive(pid):
        if time.monotonic() > deadline:
            raise RuntimeError(f"pid {pid} outlived iii kill --port {port}: {p.stdout}{p.stderr}")
        time.sleep(0.2)


def stop_all():
    """Kills every process of the LOOKOUT_ISOLATION user: none exists once this returns."""
    uid = isolation()
    if not uid:
        raise RuntimeError("LOOKOUT_ISOLATION is not set: there is no user to stop")
    for _ in range(STOP_ROUNDS):
        done = False
        # From that user, `kill -1` takes all of its processes at once: one that forks on a signal cannot outlive it.
        with contextlib.suppress(subprocess.TimeoutExpired, OSError):  # OSError: the user is at its process limit
            done = subprocess.run([*wall("/"), "/bin/sh", "-c", "kill -KILL -1; exit 0"], env={}, cwd="/", timeout=5,
                                  stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                  stderr=subprocess.DEVNULL).returncode == 0
        for proc in _started.values():
            proc.poll()  # collects our own children: a zombie is still listed
        left = leftovers("/", 0)
        if done and not left:  # the delivery can kill or freeze the killer, and an empty list then proves nothing
            return
        for pid in left:  # from root, which the delivery cannot signal
            with contextlib.suppress(ProcessLookupError):
                os.kill(pid, signal.SIGKILL)
        time.sleep(0.2)
    raise RuntimeError(f"the stop of user {uid} did not finish in {STOP_ROUNDS} rounds, "
                       f"pids left: {', '.join(map(str, left)) or 'none'}")


def read_delivery(path, cap):
    """The bytes of a file a delivery wrote. With LOOKOUT_ISOLATION it is read as the delivery's user, and an OSError
    refuses a final link, anything but a regular file, and more than `cap` bytes.

    The user changes for the whole process: call it from no thread while another one works."""
    uid = isolation()
    if not uid:
        return Path(path).read_bytes()
    groups, egid, euid = os.getgroups(), os.getegid(), os.geteuid()
    try:
        os.setgroups([])
        os.setegid(uid)
        os.seteuid(uid)
        with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as f:
            if not stat.S_ISREG(os.fstat(f.fileno()).st_mode):
                raise OSError(f"{path} is not a regular file")
            data = f.read(cap + 1)
    finally:
        os.seteuid(euid)
        os.setegid(egid)
        os.setgroups(groups)
    if len(data) > cap:
        raise OSError(f"{path} is over {cap} bytes")
    return data


def _of_user(uid):
    """The pids whose real, effective, saved or file system uid is `uid`."""
    pids = []
    for name in filter(str.isdecimal, os.listdir(PROC)):
        with contextlib.suppress(FileNotFoundError, ProcessLookupError):  # it ended since the listing
            status = Path(PROC, name, "status").read_text(errors="replace")
            if str(uid) in re.search(r"^Uid:(.*)$", status, re.M)[1].split():
                pids.append(int(name))
    return sorted(pids)


def listening(port):
    """The pids that listen on `port`."""
    out = subprocess.run(["lsof", "-nP", f"-iTCP:{port}", "-sTCP:LISTEN", "-t"], stdout=subprocess.PIPE,
                         stderr=subprocess.DEVNULL, text=True).stdout
    return {int(pid) for pid in out.split()}


def leftovers(trial, t0, shared=True):
    """This user's processes since `t0` that run from or in the trial, or, if `shared`, from the toolchain.

    With LOOKOUT_ISOLATION: every process of that user."""
    uid = isolation()
    if uid:
        return _of_user(uid)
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
    trial = os.path.realpath(trial)
    roots = (trial, os.path.realpath(T)) if shared else (trial,)

    def under(pid, kind, *roots):
        return any((files.get((pid, kind), "") + "/").startswith(root + "/") for root in roots)

    # `ps` gives whole seconds.
    return [pid for pid, uid, start in _ps() if uid == os.getuid() and start >= int(t0)
            and (under(pid, "txt", *roots) or under(pid, "cwd", trial))]


def probe(trial):
    trial = os.path.realpath(trial)
    if not PLAN:
        print("LOOKOUT_PLAN is not set: the canary in the plan's folder is not tested", flush=True)
    os.makedirs(f"{os.path.dirname(trial)}/.wall-sibling", exist_ok=True)
    beside = f"{os.path.dirname(trial)}/.wall-{os.getpid()}"
    with socket.socket(socket.AF_UNIX) as s:
        s.bind(beside)
        try:
            s.listen()
            # The script's text goes as an argument: under the wall bash cannot read this repository.
            p = subprocess.run([*wall(trial), "/bin/bash", "-c", (HERE / "wall_probe.sh").read_text(),
                                "wall_probe.sh", trial, T, OWNER_HOME, PRIVATE, str(os.getpid()), beside, *CANARIES],
                               env=env_map(trial), cwd=trial, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                               text=True, timeout=900)
        finally:
            os.unlink(beside)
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
            print("OK  " if good else "FAIL", f"{name}: runtime {seen.get(name)}, hello::{name} -> {answer}",
                  flush=True)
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
