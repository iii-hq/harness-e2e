#!/usr/bin/env python3
"""Runs one trial: preflight, one send, a poll a minute, and the cut that leaves a snapshot and the evidence.

`lk_run.py --execution <id> --arm <arm> --block <n> --level <id> --model <M> --effort <E>` writes under
`$LOOKOUT_ROOT/<id>/<arm>-b<n>/`. `--no-send` does everything but the send. Any other run draws on a subscription.
`void` in `trial.json` is what the runner itself saw void the trial; lk_break.py reads the rest from the evidence.
"""
import argparse
import contextlib
import hashlib
import json
import os
import shutil
import signal
import subprocess
import sys
import tarfile
import time
import uuid
from pathlib import Path

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent))
import lk_arms  # noqa: E402
import lk_break  # noqa: E402
import lk_private  # noqa: E402
import lk_reach  # noqa: E402
import lk_seed  # noqa: E402
import lk_signin  # noqa: E402
import lk_stack  # noqa: E402

POLL_S, IDLE_S, SIGNIN_S = 60, 3600, 300
DEAD_POLLS = 5  # polls in a row without an answer: the harness is gone, not slow
SOCKET_BYTES = 103  # the longest path macOS gives a Unix socket
# A bound for the name of a socket of Claude Code's daemon, not confirmed live: `<8 characters>.claim.sock` fits.
DAEMON_SOCKET = 20
READ_MIB = 128  # of one of the vendor's files; a longer one is read from its end
SIGNIN_MESSAGE = "Reply with the word OK."
DONE = ("completed", "failed", "cancelled")  # of a turn
LEFT_OUT = ("target", "node_modules", ".venv", "venv", "__pycache__", ".iii", ".worktrees")  # as PRODUCT.md says
TRANSCRIPTS = {"claude-cli": ("cred/claude-code/projects", "claude/projects"),
               "codex-cli": ("cred/openai-codex/sessions", "codex/sessions")}
ERRORS = (RuntimeError, OSError, ValueError, subprocess.SubprocessError, tarfile.TarError)


class Trial:
    def __init__(self, args):
        self.args, self.arm = args, args.arm
        self.family, kind = args.arm.split("-")
        self.vendor = kind == "cli"
        # The agent's own `pwd -P` must be the path the record names.
        self.execution = Path(os.path.realpath(lk_stack.ROOT), args.execution)
        self.dir = str(self.execution / f"{args.arm}-{'signin' if args.signin else f'b{args.block}'}")
        self.limit_min = args.limit_min or lk_private.level(args.level)["limit_min"]
        self.limit_s = SIGNIN_S if args.signin else self.limit_min * 60
        self.sid = str(uuid.uuid4())
        self.stack = self.started = self.quiet = self.mark = self.moved = self.stack_t0 = None
        self.login_moved, self.secrets, self.seen = False, [], {}
        self.rows, self.metrics, self.usage, self.sessions = [], {}, {}, {}
        self.credential, self.leftovers = {}, []
        self.record = {"arm": args.arm, "family": self.family, "level": args.level, "limit_min": self.limit_s // 60,
                       "effort": args.effort, "session_id": self.sid, "work": f"{self.dir}/work", "t0": None,
                       "t_end": None, "end": "error", "void": "interrupted", "tokens": None, "versions": {},
                       "errors": []}

    def call(self, function, payload):
        return lk_stack.call(self.stack["port"], function, payload)

    def own(self, path):
        """Where one of the runner's own files is. The wall keeps the agent from it, and a link there is refused."""
        file = f"{self.dir}/{path}"
        if os.path.realpath(file) != file:
            raise RuntimeError(f"{path} is a link")
        return file

    def write(self, path, text):
        """The one writer of evidence: the trial's credential never reaches it, and `seen` says where it was."""
        self.seen.pop(path, None)
        self.find(path, text.encode())
        for secret in self.secrets:
            text = text.replace(secret, "<redacted>")
        file = Path(self.own(path))
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)

    def write_json(self, path, value):
        self.write(path, json.dumps(value, indent=2) + "\n")

    def find(self, path, data):
        if any(secret.encode() in data for secret in self.secrets):
            self.seen[path] = [n for n, line in enumerate(data.split(b"\n"), 1)
                               if any(secret.encode() in line for secret in self.secrets)]

    @contextlib.contextmanager
    def noting(self, what):
        """A step that fails is recorded, and the cut goes on."""
        try:
            yield
        except Exception as e:
            self.record["errors"].append(f"{what}: {e}")

    def files(self, folder, pattern="*"):
        """The regular files under a folder of the trial. The agent may have linked one out of it."""
        base = Path(self.dir, folder)
        if not os.path.realpath(base).startswith(f"{self.dir}/"):  # rglob would walk what it leads to
            return []
        return [path for path in sorted(base.rglob(pattern))
                if path.is_file() and os.path.realpath(path).startswith(f"{self.dir}/")]


# Before the send.

def refuse(t):
    """What refuses a trial before it has a folder."""
    lk_stack.first_port()
    # provider-claude-code binds the first, and Claude Code's daemon the second, in a folder named by a hash.
    sock = max(f"{t.dir}/stack/claude-code-state/hook.sock",
               f"{t.dir}/tmp/cc-daemon-{os.getuid()}/{'?' * 8}/{'?' * DAEMON_SOCKET}", key=len)
    if t.arm == "claude-cli" and len(sock.encode()) > SOCKET_BYTES:
        raise RuntimeError(f"the execution's name is {len(sock.encode()) - SOCKET_BYTES} bytes too long for {sock}")
    if t.arm == "claude-cli" and not (t.args.signin or t.args.no_send):
        file = t.execution / "claude-cli-signin/signin-turn.json"
        turn = json.loads(file.read_text()) if file.exists() else {}
        if turn.get("status") != "completed" or turn["trust_card"] or turn["unwalled"]:
            raise RuntimeError(f"no passed sign-in turn of claude-cli in this execution: {turn or f'no {file}'}")


def preflight(t):
    lk_stack.make_trial(t.dir)
    for name in ("evidence", "snapshot"):
        os.makedirs(f"{t.dir}/{name}")
    made = lk_seed.make(f"{t.dir}/work", t.args.level, t.limit_min)
    message = SIGNIN_MESSAGE if t.args.signin else Path(t.dir, "work/TASK.md").read_text()
    t.payload = lk_arms.send_payload(t.arm, t.sid, message, t.args.model, t.args.effort, f"{t.dir}/work")
    t.record.update(tree_sha256=made["tree_sha256"], message_sha256=hashlib.sha256(message.encode()).hexdigest(),
                    model=t.args.model, model_id=t.payload["model"], max_turns=t.payload["options"].get("max_turns"))
    if not t.args.fake_agent:
        sign_in(t)
    if not lk_stack.probe(t.dir):
        raise RuntimeError("the wall probe failed")
    start(t)
    check(t)


def second_way_in(family):
    """Whether lk_signin.py found that the vendor's own CLI refuses the access token in its sign-in file."""
    report = Path(lk_stack.ROOT, f"signin-{family}.json")
    line, first = {"claude": ("claude auth status", ".credentials.json"),
                   "codex": ("codex login status", "access token only")}[family]
    return report.exists() and json.loads(report.read_text())["lines"][line]["path"] != first


def sign_in(t):
    t.second = t.vendor and second_way_in(t.family)
    move = t.second and t.family == "codex"
    t.credential = lk_signin.credential(t.family, t.dir, t.limit_s // 60, move_codex_login=move)
    t.login_moved = move
    read_tokens(t)


def read_tokens(t):
    path, block = {"claude": ("claude-code/.credentials.json", "claudeAiOauth"),
                   "codex": ("openai-codex/auth.json", "tokens")}[t.family]
    login = json.loads(read(t, Path(t.dir, "cred", path)))[block]
    t.secrets += [value for key, value in login.items() if "token" in key.lower() and value
                  and isinstance(value, str) and value not in t.secrets]


def start(t):
    port = lk_stack.first_port()  # another run may have started during the preflight
    t.url, t.compose = f"ws://127.0.0.1:{port}", lk_arms.stack(t.arm, port, t.dir)
    if t.args.fake_agent:
        use_fake_agent(t)
    if t.arm == "claude-cli":
        lk_arms.claude_home(t.dir, t.sid, t.url, token_in_env=t.second)
    containers = yaml.safe_load(Path(t.compose).read_text())["containers"]
    commit = subprocess.run(["git", "-C", str(lk_arms.HERE), "rev-parse", "HEAD"], stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL, text=True).stdout.strip()
    t.record.update(port=port, wall_ports=lk_stack.fence(t.dir), versions={"commit": commit, "containers": {
        name: container.get("version") for name, container in containers.items()}})
    t.started = time.time()
    t.stack = lk_stack.up(t.compose, lk_stack.env_map(t.dir), t.dir)


def use_fake_agent(t):
    """The `codex` entry runs a copy of the binary, since the wall denies any place outside the trial."""
    stack, folder = yaml.safe_load(Path(t.compose).read_text()), f"{t.dir}/stack"
    entry = stack["containers"]["acp-client"]["config_override"]["agents"]["codex"]
    entry["command"] = shutil.copy(t.args.fake_agent, folder)
    entry["env"]["FAKE_ACP_ENV"] = f"{folder}/fake-acp-env.jsonl"
    if "FAKE_ACP_SCRIPT" in os.environ:
        entry["env"]["FAKE_ACP_SCRIPT"] = shutil.copy(os.environ["FAKE_ACP_SCRIPT"], folder)
    Path(t.compose).write_text(json.dumps(stack))
    del t.payload["model"]  # acp-client refuses one the agent does not list


def check(t):
    """What the running stack must show before it gets the message."""
    port, harness = t.stack["port"], t.payload.get("harness", "iii")

    def ready(answer):
        return any(row["id"] == harness and row["state"] == "ready" for row in answer["harnesses"])

    if not ready(lk_reach.wait(port, "harness::harnesses::list", {}, ready)):
        raise RuntimeError(f"the harness {harness} is not ready")
    if not t.args.fake_agent:
        model = t.payload["model"]
        answer = lk_reach.wait(port, "harness::harnesses::models", {"harness": harness},
                               lambda answer: any(row["id"] == model for row in answer["models"]))
        lk_break.refuse_unoffered(answer, model, t.args.effort)
    t.record["versions"]["base_kit"] = same_base_kit(t)
    if t.arm == "claude-cli":
        lk_arms.skip_permissions(port)
    parity(t)


def same_base_kit(t):
    """The base kit iii-directory installed, which must be the one of the execution's first run."""
    kit, file = lk_arms.base_kit(t.dir), t.execution / "base-kit.json"
    if not file.exists():
        file.write_text(json.dumps(kit, indent=2) + "\n")
    first = json.loads(file.read_text())
    if kit != first:
        raise lk_arms.BaseKitMissing(f"iii/base is {kit['version']} and not the {first['version']} of {file}, "
                                     "or a file of it differs")
    return kit


def parity(t):
    """`env_keys` and `note_sha256` of parity.json; lk_break.py completes the file."""
    ours, note = {**lk_stack.env_map(t.dir), "III_URL": t.url}, None

    # The other III_ names say who runs, such as the worker's or the session's; macOS adds the `__CF_` one itself.
    def shared(env):
        return sorted(key for key in env if key in ours or not key.startswith(("III_", "__CF_")))

    # What a Codex shell gets is read from the fake agent (plan, Task 11, pass 2).
    keys = {"iii": None, "vendor": sorted(ours) if t.family == "claude" else None}
    if t.arm == "claude-cli":
        keys["vendor"] = shared(json.loads(Path(t.dir, "cred/claude-code/settings.json").read_text())["env"])
        note = hashlib.sha256(lk_arms.NOTE.read_bytes()).hexdigest()
    elif not t.vendor:
        lines = t.call("shell::exec", {"command": "printenv"})["stdout"].splitlines()
        env = dict(line.split("=", 1) for line in lines if "=" in line)
        lost = [key for key in ours if key not in env]
        if lost or env["III_URL"] != t.url:
            raise RuntimeError(f"an iii shell lacks {lost}, and its III_URL is {env.get('III_URL')}")
        keys["iii"] = shared(env)
    t.write_json("parity.json", {"env_keys": keys, "note_sha256": note})
    if None not in keys.values() and keys["iii"] != keys["vendor"]:
        raise RuntimeError("an iii shell and the vendor's side differ in the keys "
                           f"{sorted(set(keys['iii']) ^ set(keys['vendor']))}, see parity.json")


def send(t):
    """The one message of the trial. Nothing else in this file sends."""
    t.stack_t0 = Path(t.compose).read_text()
    t.record["t0"] = time.time()  # a send whose answer is lost may have started the turn, so it gets the whole cut
    if not t.args.no_send:
        answer = t.call("harness::send", t.payload)
        if answer.get("accepted") is not True or any(answer.get(key) for key in ("merged", "queued", "deduplicated")):
            raise RuntimeError(f"harness::send started no new turn: {answer}")
    t.record["t0"] = t.moved = time.time()


# While it runs.

def watch(t):
    """Polls until the trial is over; (`end`, `void`). `last_poll` is the one of the limit."""
    failed, deadline = 0, t.record["t0"] + t.limit_s
    while time.time() < deadline:
        try:
            row, failed = poll(t), 0
        except ERRORS as e:
            failed += 1
            if t.arm == "claude-cli":  # the wall is checked also when the engine does not answer
                with t.noting("the wall check"):
                    pids = outside(t)
                    if pids:
                        t.rows.append({"minute": round((time.time() - t.record["t0"]) / 60, 1), "functions": [],
                                       "status": None, "tree": {"sessions": []}, "turn": None, "unwalled": pids})
                        return "error", "outside-the-wall"
            if failed == DEAD_POLLS or not lk_stack._alive(t.stack["pid"]):
                t.record["errors"].append(f"the engine or its harness is gone: {e}")
                return "error", None
        else:
            over = verdict(t, row)
            if over:
                return over
        time.sleep(max(0, min(POLL_S, deadline - time.time())))
    return "limit", None


def poll(t):
    """One row of `poll.jsonl`. Raises when the engine or its harness does not answer."""
    minute = round((time.time() - t.record["t0"]) / 60, 1)
    sessions = t.call("harness::session-tree", {"root_session_id": t.sid})["sessions"]
    for node in sessions:
        meta = (t.call("session::get", {"session_id": node["session_id"]}) or {}).get("meta") or {}
        node["harness"] = meta.get("harness")
        if t.vendor and node["session_id"] != t.sid:
            node["status"] = t.call("harness::status", {"session_id": node["session_id"]})
    listed = t.call("engine::functions::list", {"prefix": "lookout::"})["functions"]
    row = {"minute": minute, "functions": sorted(f["function_id"] for f in listed if f["namespace"] == "default"),
           "status": t.call("harness::status", {"session_id": t.sid}), "tree": {"sessions": sessions}, "turn": None}
    if t.vendor:
        # The record of a foreign turn: the effort its harness was given.
        row["turn"] = t.call("harness::state::get", {"scope": "harness_ext_turn", "key": t.sid})
        row["vendor_files"] = vendor_files(t)
    else:
        transcripts(t)
        row.update(tokens=t.metrics["totals"]["output_tokens"], complete=t.metrics["complete"])
    if t.arm == "claude-cli":
        cards = t.call("harness::ask::list", {"session_id": t.sid, "state": "open"})["entries"]
        row["trust_card"] = any(card["question_id"].startswith("cc_trust_") for card in cards)
        row["unwalled"] = outside(t)
    t.rows.append(row)
    write_polls(t)
    return row


def outside(t):
    return lk_arms.unwalled(lk_stack.leftovers(t.dir, t.started), f"{lk_private.PRIVATE}/CANARY")


def write_polls(t):
    t.write("evidence/poll.jsonl", "".join(json.dumps(row) + "\n" for row in t.rows))


def transcripts(t):
    """Reads the messages of each session that moved: an agent that stops its own stack takes them with it."""
    t.metrics = t.call("harness::metrics", {"root_session_id": t.sid, "omit_context": True, "omit_traces": True})
    for usage in t.metrics["by_session"]:
        sid = usage["session_id"]
        if t.usage.get(sid) != usage:
            messages, ask = [], {"session_id": sid, "limit": 500, "include_custom": True}
            while ask:
                page = t.call("session::messages", ask)
                messages += page["messages"]
                ask = {**ask, "cursor": page["next_cursor"]} if page.get("next_cursor") else None
            t.sessions[sid], t.usage[sid] = {"messages": messages}, usage


def part(row, *keys):
    """A value of a row that the agent can have written."""
    for key in keys:
        row = row.get(key) if isinstance(row, dict) else None
    return row


def read(t, path):
    """The text of a file the agent can make a link at any time, by a program behind the wall.

    One over the bound starts at a whole line: half a token would not be found and redacted.
    """
    skip = max(0, -(-path.stat().st_size // 2 ** 20) - READ_MIB)
    text = walled(t, "/bin/dd", f"if={path}", "bs=1048576", f"skip={skip}", f"count={READ_MIB}",
                  timeout=60).decode(errors="replace")
    return text.partition("\n")[2] if skip else text


def rows_of(t, path):
    """The rows of a vendor's file, none when it cannot be read. An unfinished line is no row."""
    try:
        text = read(t, path)
    except ERRORS:
        return []
    return [row for row in map(lk_break._parsed, text.split("\n")) if isinstance(row, dict)]


def vendor_files(t):
    """What the vendor's own files say so far, never compared with an iii arm's tokens."""
    if t.arm == "claude-cli":
        lines, usage = 0, {}
        for path in t.files(TRANSCRIPTS[t.arm][0], "*.jsonl"):
            rows = rows_of(t, path)
            lines += len(rows)
            for row in rows:
                # Each block of a message is a line of its own, with the usage of the whole message.
                key, count = part(row, "message", "id"), part(row, "message", "usage", "output_tokens")
                # The agent can write these rows: a key or a count of another type would end the poll.
                if row.get("type") == "assistant" and isinstance(key, str) and isinstance(count, int):
                    usage[key] = count
        return {"lines": lines, "output_tokens": sum(usage.values())}
    rollouts = t.files(TRANSCRIPTS[t.arm][0], "rollout-*.jsonl")
    newest = rows_of(t, max(rollouts, key=lambda path: path.name)) if rollouts else []
    counts = [row["payload"] for row in newest if part(row, "payload", "type") == "token_count"]
    last = counts[-1] if counts else {}
    return {"output_tokens": part(last, "info", "total_token_usage", "output_tokens"),
            "rate_limits": last.get("rate_limits")}


def done(status):
    return (bool(status) and status["status"] in DONE and not status.get("expects_wake")
            and not status.get("open_asks"))


def ended(t, row):
    """The root turn is over, and no nested session works on."""
    if t.args.no_send:
        return True
    # `harness::metrics` covers an iii tree, and never calls one with a vendor's session in it complete.
    rest = (all(node["status"] is None or done(node["status"]) for node in row["tree"]["sessions"] if "status" in node)
            if t.vendor else row["complete"])
    return done(row["status"]) and rest


def verdict(t, row):
    """(`end`, `void`) when this poll ends the trial."""
    now, status = time.time(), row["status"] or {}
    if row.get("trust_card"):
        return "error", "trust-card"
    if row.get("unwalled"):
        return "error", "outside-the-wall"
    stop = lk_break.stopped(status)
    if stop:  # acp-client's own stops are the agent process's end, the others the plan's or the sign-in's
        return ("error" if stop[0].startswith("acp-") else "stopped"), None
    if ended(t, row):
        t.quiet = now if t.quiet is None else t.quiet
        quiet_s = 0 if t.args.signin else t.args.quiet_min * 60
        return ("quiet", None) if now - t.quiet >= quiet_s else None
    t.quiet = None
    sessions = [node["session_id"] for node in row["tree"]["sessions"]]
    mark = row["vendor_files"] if t.vendor else [t.metrics["totals"], sessions]
    if mark != t.mark or status.get("status") in DONE:  # only an open root turn can be idle
        t.mark, t.moved = mark, now
    # acp-client stops an idle Codex turn itself, and a turn that waits on a person is not idle.
    if t.arm != "codex-cli" and not status.get("open_asks") and now - t.moved >= IDLE_S:
        return "idle", None
    return None


# The cut.

def cut(t):
    t.record["t_end"] = time.time()
    sent = t.record["t0"] is not None
    each(t, [*((new_tokens, snapshot, last_poll, stop, new_tokens, evidence) if sent else ()), kill, leftovers,
             new_listeners, new_tokens, give_back, *((search,) if sent else ()), finish])


def each(t, steps):
    """Runs every step, also when a second Ctrl-C ends one: the stack and the login never stay behind."""
    if steps:
        try:
            with t.noting(steps[0].__name__):
                steps[0](t)
        except BaseException:
            t.record["void"] = t.record["void"] or "interrupted"
            raise
        finally:
            each(t, steps[1:])


def new_tokens(t):
    """Codex refreshes a login that holds its refresh token; no other login can change in a trial."""
    if t.login_moved:
        read_tokens(t)


def last_poll(t):
    """What the last minute brought. After the snapshot: the graded folder is the one at the limit."""
    if t.record["end"] == "limit":
        t.record["void"] = (verdict(t, poll(t)) or (None, None))[1]


def give_back(t):
    if t.login_moved:
        lk_signin.give_back(t.dir)


def walled(t, *argv, into=None, timeout=600, **env):
    """A program over the agent's own files, which can hold a link or a git setting that leads out of the trial.

    The runner opens the file it fills (`into`), since the wall denies the program the runner's folders.
    """
    with open(t.own(into), "xb") if into else contextlib.nullcontext(subprocess.PIPE) as out:
        p = subprocess.run([*lk_stack.wall(t.dir), *argv], stdin=subprocess.DEVNULL, stdout=out,
                           stderr=subprocess.PIPE, env={**lk_stack.env_map(t.dir), **env}, cwd=t.dir, timeout=timeout)
    if p.returncode:
        raise RuntimeError(f"{' '.join(argv[:4])} failed: {p.stderr.decode(errors='replace').strip()[-500:]}")
    return p.stdout


def git(t, *args, into=None):
    return walled(t, "/usr/bin/git", "-C", f"{t.dir}/work", *args, into=into)


def snapshot(t):
    """All the grader gets: the folder, its refs and the stack's file as they are now."""
    record = {"work": t.record["work"], "branch": None}
    t.write_json("snapshot/trial.json", record)
    with t.noting("work.tar"):  # tar keeps the rest when a file changes under it
        walled(t, "/usr/bin/tar", "-cf", "-", *(f"--exclude={name}" for name in LEFT_OUT), "-C", f"{t.dir}/work", ".",
               into="snapshot/work.tar", COPYFILE_DISABLE="1")  # no `._` files from macOS
    with t.noting("refs.bundle"):
        git(t, "bundle", "create", "-q", "-", "--all", into="snapshot/refs.bundle")
        mine = git(t, "branch", "--show-current").decode().strip()
        heads = git(t, "for-each-ref", "--sort=-committerdate", "--format=%(refname)", "refs/heads").decode().split()
        record["branch"] = next((head[len("refs/heads/"):] for head in heads if head != f"refs/heads/{mine}"), None)
        t.write_json("snapshot/trial.json", record)
    t.write("snapshot/stack-t0.yaml", t.stack_t0)
    # The agent can have put a link in place of its stack's file.
    t.write("snapshot/stack-cut.yaml", walled(t, "/bin/cat", t.compose).decode(errors="replace"))


def stop(t):
    with t.noting("harness::stop"):
        t.call("harness::stop", {"session_id": t.sid, "quiet_deadlines": True})


def evidence(t):
    write_polls(t)
    if t.vendor:
        source, target = TRANSCRIPTS[t.arm]
        with t.noting("evidence"):
            t.own(source)
        for path in t.files(source):
            name = f"evidence/{target}/{path.relative_to(Path(t.dir, source))}"
            with t.noting(name):
                t.write(name, read(t, path))
                if path.stat().st_size > READ_MIB * 2 ** 20:
                    raise RuntimeError(f"only its end is kept, {READ_MIB} MiB")
        t.record["vendor_files"] = vendor_files(t)
    else:
        t.usage.clear()
        with t.noting("last transcripts"):
            transcripts(t)
        t.write_json("evidence/metrics.json", t.metrics)
        for sid, answer in t.sessions.items():
            t.write_json(f"evidence/sessions/{sid}.json", answer)
        t.record["tokens"] = (t.metrics.get("totals") or {}).get("output_tokens")
    t.write_json("evidence/compose-status.json", t.call("compose::status", {}))


def kill(t):
    if t.stack:
        lk_stack.down(**t.stack)


def leftovers(t):
    """Stops by PID what outlived the stack. Claude Code's background session does so by design."""
    if t.started is None:
        return
    found = {}

    def left():
        pids = lk_stack.leftovers(t.dir, t.started)
        for pid in pids:
            if pid not in found:
                exe = subprocess.run(["ps", "-p", str(pid), "-o", "comm="], stdout=subprocess.PIPE,
                                     text=True).stdout.strip()
                found[pid] = {"pid": pid, "exe": exe,
                              "expected": t.arm == "claude-cli" and os.path.basename(exe) == "claude"}
        return pids

    pids = left()
    for sig, seconds in ((signal.SIGTERM, 10), (signal.SIGKILL, 5)):
        for pid in pids:
            with contextlib.suppress(ProcessLookupError):
                os.kill(pid, sig)
        deadline = time.monotonic() + seconds
        while pids and time.monotonic() < deadline:
            time.sleep(0.2)
            pids = left()
    t.leftovers = [{**row, "survived": row["pid"] in pids} for row in found.values()]


def new_listeners(t):
    """The ports that opened while the trial ran, which its wall did not deny."""
    if t.started is not None:
        t.record["new_listeners"] = sorted(set(lk_stack.listeners()) - set(t.record["wall_ports"]))


def search(t):
    """Looks for the credential in what the grader gets, and hashes the folder there as lk_seed.py does the seed."""
    void, t.record["void"] = t.record["void"], t.record["void"] or "snapshot"  # until the tar is read to its end
    digests = []
    for name in os.listdir(f"{t.dir}/snapshot"):
        t.own(f"snapshot/{name}")
    with tarfile.open(f"{t.dir}/snapshot/work.tar") as tar:
        for member in tar:
            if member.isfile():
                name, data = os.path.normpath(member.name), tar.extractfile(member).read()
                t.find(f"work/{name}", data)
                if not name.startswith(".git/"):
                    digests.append(f"{name}\0{hashlib.sha256(data).hexdigest()}\n")
    t.write("snapshot/tree_sha256", hashlib.sha256("".join(sorted(digests)).encode()).hexdigest() + "\n")
    t.record["void"] = void
    for path in t.files("work"):  # what the tar leaves out
        name = path.relative_to(t.dir)
        if set(name.parts) & set(LEFT_OUT):
            with t.noting("search"):
                t.find(str(name), path.read_bytes())
    names = dict(line.partition(" ")[::2] for line in git(t, "rev-list", "--objects", "--all").decode(
        errors="replace").splitlines())
    out, at = git(t, "cat-file", "--batch", "--batch-all-objects"), 0  # a commit that no ref holds is in `.git` too
    while at < len(out):
        header, _, _ = out[at:at + 200].partition(b"\n")
        oid, _, size = header.decode().split()
        at += len(header) + 1
        t.find(f"refs/{names.get(oid) or oid}", out[at:at + int(size)])
        at += int(size) + 1
    kept = [*t.files("evidence"), *t.files("snapshot", "stack-*.yaml")]
    missed = [str(path) for path in kept if any(secret.encode() in path.read_bytes() for secret in t.secrets)]
    if missed:
        raise RuntimeError(f"the credential is still in {', '.join(missed)}")


def finish(t):
    """The files that tell how the trial ended; the level and the limit reach its folder only now."""
    t.write_json("evidence/leftovers.json", t.leftovers)
    if t.args.signin:
        last = t.rows[-1] if t.rows else {}
        t.write_json("signin-turn.json", {
            "arm": t.arm, "status": (last.get("status") or {}).get("status"), "model": t.record.get("model_id"),
            "trust_card": any(row.get("trust_card") for row in t.rows),
            "unwalled": sorted({pid for row in t.rows for pid in row.get("unwalled", ())}), "leftovers": t.leftovers})
    t.write_json("evidence/trial.json", t.record)
    seen = [{"file": file, "line": line} for file, lines in sorted(t.seen.items()) for line in lines]
    t.write_json("evidence/credential.json", {**t.credential, "credential_seen": seen})


def run(args):
    """Runs the trial and returns its record. A trial that was refused before its send has no `t0`."""
    t = Trial(args)
    refuse(t)
    os.makedirs(t.execution, exist_ok=True)
    if os.path.lexists(t.dir):  # before the cut below could touch the trial that owns it
        raise FileExistsError(f"{t.dir} exists: a trial runs once")
    try:
        try:
            preflight(t)
            send(t)
        except ERRORS as e:
            t.record["errors"].append(f"{type(e).__name__}: {e}")
            t.record["void"] = ("base-kit" if isinstance(e, lk_arms.BaseKitMissing) else
                                "send" if t.record["t0"] else "preflight")
        else:
            t.record["end"], t.record["void"] = watch(t)
    finally:
        cut(t)
    return t.record


def parse(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--execution", required=True, help="the folder of this execution under $LOOKOUT_ROOT")
    parser.add_argument("--arm", choices=lk_arms.ARMS, required=True)
    parser.add_argument("--block", type=int, required=True)
    parser.add_argument("--level", default="L4")
    parser.add_argument("--model", help="a key of models.json; only --no-send and --fake-agent have a default")
    parser.add_argument("--effort")
    parser.add_argument("--limit-min", type=int, help="the level's own when left out")
    parser.add_argument("--quiet-min", type=int, default=5)
    parser.add_argument("--fake-agent", metavar="BINARY", help="codex-cli runs this agent, with no credential")
    kind = parser.add_mutually_exclusive_group()
    kind.add_argument("--no-send", action="store_true", help="everything but the send")
    kind.add_argument("--signin", action="store_true", help="the arm's sign-in turn: one fixed message, 5 minutes")
    args = parser.parse_args(argv)
    if args.fake_agent and args.arm != "codex-cli":
        parser.error("--fake-agent is for codex-cli")
    if not (args.no_send or args.fake_agent) and not (args.model and args.effort):
        parser.error("a run that sends names its --model and its --effort")
    models = json.loads(lk_arms.MODELS.read_text())[args.arm.split("-")[0]]
    if args.model and args.model not in models:
        parser.error(f"models.json has no {args.model} for {args.arm}, only {', '.join(models)}")
    args.model = args.model or next(iter(models))
    args.effort = args.effort or "high"
    return args


def main(argv=None):
    args = parse(argv)
    record = run(args)
    print(json.dumps({key: record[key] for key in ("arm", "end", "void", "errors", "tokens")}, indent=2))
    return 1 if record["void"] or record["errors"] else 0


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))  # its default action skips the cut
    sys.exit(main())
