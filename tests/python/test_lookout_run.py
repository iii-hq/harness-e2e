"""One trial from its preflight to its cut, and the block that runs a round of them.

`sandbox-exec`, `ps`, `lsof` and `cp` are fakes on PATH. `iii` is answered in this process, at the one function
that starts it (`lk_stack._iii`), so that its answers follow the test's clock.
"""
import base64
import contextlib
import hashlib
import importlib.util
import io
import json
import os
import random
import subprocess
import sys
import tarfile
import tempfile
import time
import types
import unittest
from pathlib import Path
from unittest import mock

import yaml

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "tests/python/fixtures/lookout"


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/lookout/{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


BLOCK = load("lk_block")
RUN = BLOCK.lk_run
STACK, ARMS = RUN.lk_stack, RUN.lk_arms
FOUR = ("claude-cli", "claude-iii", "codex-cli", "codex-iii")
MODEL = {"claude": "claude-opus-5-6", "codex": "gpt-6.3-astra"}
TOKEN = "invented-claude-token"
# Compose itself installs the base kit here, then answers on the engine's port until `iii kill` leaves its file.
FAKE_ENGINE = """import json, os, shutil, socket, sys
tmp, file = sys.argv[1], sys.argv[-1]
text = open(file).read()
with open(tmp + "/up.json", "w") as f:
    json.dump({"cwd": os.getcwd(), "file": file, "text": text}, f)
if os.path.isdir(tmp + "/kit"):
    shutil.copytree(tmp + "/kit", os.path.dirname(file), dirs_exist_ok=True)
port = int(text.split("127.0.0.1:")[1].split('"')[0])
stop = "%s/stop-%d" % (tmp, port)
if os.path.exists(stop):  # of an earlier trial on the port
    os.remove(stop)
s = socket.create_server(("127.0.0.1", port))
s.settimeout(0.02)
while not os.path.exists(stop) and os.path.isdir(tmp):
    try:
        s.accept()[0].close()
    except socket.timeout:
        pass
"""
FAKE_SANDBOX = """shift 2
case "$1" in
  iii) exec '{python}' -B '{tmp}/engine.py' '{tmp}' "$@";;
  /bin/bash) cat '{tmp}/probe';;
  /bin/cat|/bin/dd) case "$(realpath "${{2#if=}}")" in '{tmp}/private/'*) exit 1;; esac; exec "$@";;
  *) exec "$@";;
esac
"""
# `procs` holds one `<pid> <name> <executable>` a line; a process is listed while it lives.
FAKE_PS = """[ "$1" = -p ] && {{ sed -n "s/^$2 [^ ]* //p" '{tmp}/procs'; exit; }}
while read -r pid name exe; do
  kill -0 "$pid" 2>/dev/null && echo "$pid {uid} Thu Dec 31 10:00:00 2099"
done < '{tmp}/procs'
exit 0
"""
# `ports` holds what listens, as lsof names it.
FAKE_LSOF = """if [ "$1" = -nP ]; then
  [ -s '{tmp}/ports' ] || exit 1
  echo 'COMMAND PID NAME'; sed 's/.*/x 1 TCP & (LISTEN)/' '{tmp}/ports'; exit
fi
printf 'p1\\nfcwd\\nn/\\n'
while read -r pid name exe; do printf 'p%s\\nfcwd\\nn/\\nftxt\\nn%s\\n' "$pid" "$exe"; done < '{tmp}/procs'
"""


def sha(data):
    return hashlib.sha256(data).hexdigest()


class Clock:
    def __init__(self):
        self.now = time.time()

    def time(self):
        return self.now

    monotonic = time

    def sleep(self, seconds):
        self.now += seconds
        if seconds < 1:  # a wait for a real process
            time.sleep(0.01)


class Iii:
    """The engine of the running trial. `script(minute)` changes what it says at a minute after the send."""

    def __init__(self, tmp, clock):
        self.tmp, self.clock, self.calls, self.sent_at, self.refuse = tmp, clock, [], None, set()
        self.script, self.on = (lambda minute: {}), {}

    def names(self):
        return [name for name, _ in self.calls]

    def payloads(self, name):
        return [payload for called, payload in self.calls if called == name]

    def folder(self):
        return os.path.dirname(os.path.dirname(json.loads(Path(self.tmp, "up.json").read_text())["file"]))

    def __call__(self, *args, timeout):
        if args[0] == "kill":
            self.calls.append(("kill", args[2]))
            Path(self.tmp, f"stop-{args[2]}").touch()
            return subprocess.CompletedProcess(args, 0, "", "")
        name, payload = args[3], json.loads(args[5])
        self.calls.append((name, payload))
        if name in self.on:
            self.on[name]()
        if name in self.refuse:
            return subprocess.CompletedProcess(args, 1, "", "function_not_found")
        return subprocess.CompletedProcess(args, 0, json.dumps(self.answer(name, payload)), "")

    def answer(self, name, payload):
        minute = (self.clock.now - self.sent_at) / 60 if self.sent_at else None
        say = {"status": "running", "open_asks": 0, "complete": False, "tokens": 0, "children": {},
               "functions": [], "cards": [], "failure": None, "text": "Working."}
        say.update(self.script(minute) if self.sent_at else {})
        sid = payload.get("session_id")
        if name == "harness::send":
            self.sent_at = self.clock.now
            return {"session_id": sid, "turn_id": "t1", "accepted": True}
        if name == "harness::harnesses::list":
            return {"harnesses": [{"id": each, "state": "ready"} for each in ("iii", "claude-code", "acp-codex")]}
        if name == "harness::harnesses::models":
            ids = [row[key] for rows in json.loads(ARMS.MODELS.read_text()).values() for row in rows.values()
                   for key in ("cli", "iii")]
            return {"harness": payload["harness"],
                    "models": [{"id": each, "reasoning_efforts": [{"effort": "high"}]} for each in ids]}
        if name == "shell::exec":
            url = json.loads(Path(self.tmp, "up.json").read_text())["text"].split('"url": "')[1].split('"')[0]
            # As a real one answers on macOS, which adds the last name to a process by itself.
            env = {**STACK.env_map(self.folder()), "III_URL": url, "III_WORKER_NAME": "ide",
                   "__CF_USER_TEXT_ENCODING": "0x1F5:0x0:0x0"}
            return {"stdout": "".join(f"{key}={value}\n" for key, value in env.items())}
        if name == "harness::status":
            if not self.sent_at:
                return None
            child = say["children"].get(sid)
            return {"session_id": sid, "status": child or say["status"], "expects_wake": False, "result": say["text"],
                    "open_asks": 0 if child else say["open_asks"], "failure": say["failure"], "result_error": None}
        if name == "harness::session-tree":
            ids = [payload["root_session_id"], *say["children"]] if self.sent_at else []
            return {"sessions": [{"session_id": each, "depth": 0} for each in ids]}
        if name == "session::get":
            return {"meta": {"harness": None}}
        if name == "harness::metrics":
            ids = [payload["root_session_id"], *say["children"]] if self.sent_at else []
            return {"complete": say["complete"], "totals": {"output_tokens": say["tokens"], "by_model": []},
                    "by_session": [{"session_id": each, "output_tokens": say["tokens"]} for each in ids]}
        if name == "session::messages":  # two pages
            entry = {"message": {"role": "assistant", "content": [{"type": "text", "text": say["text"]}]}}
            return {"messages": [entry], "next_cursor": None if payload.get("cursor") else "c1"}
        if name == "harness::state::get":
            return {"harness": "claude-code", "thinking_level": "high"} if self.sent_at else None
        if name == "harness::ask::list":
            return {"entries": [{"question_id": each, "state": "open"} for each in say["cards"]]}
        if name == "engine::functions::list":
            return {"functions": [{"function_id": each, "namespace": "default"} for each in say["functions"]]}
        if name == "compose::status":
            return {"containers": [{"container": "harness", "last_error": say["text"]}]}
        return {}


def write_kit(folder, version, text="---\nname: P\n---\nText\n"):
    """Installs iii/base with its one profile as iii-directory does."""
    (folder / "agents").mkdir(parents=True, exist_ok=True)
    (folder / "agents/default.md").write_text(text)
    (folder / "kits.lock").write_text(yaml.safe_dump({"kits": {"iii/base": {
        "version": version, "files": {"agents/default.md": {"sha256": sha(text.encode())}}}}}))


def finished(at):
    """The root turn works for `at` minutes and then ends."""
    return lambda minute: {"tokens": min(minute, at), **(
        {"status": "completed", "complete": True} if minute >= at else {})}


class LookoutRun(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = os.path.realpath(tmp.name)
        self.root, self.tool, self.private, self.cred = (
            Path(self.tmp, name) for name in ("lookout", "toolchain", "private", "store"))
        for folder in (self.root, self.tool / "bin", self.tool / "cargo", self.tool / "rustup",
                       self.private / "cases", self.cred / "codex-home"):
            folder.mkdir(parents=True)
        self.fakes()
        (self.private / "CANARY").write_text("invented-canary\n")
        (self.private / "cases/public-index.json").write_text((FIXTURES / "public-index-sample.json").read_text())
        (self.cred / "claude-token").write_text(TOKEN + "\n")
        claims = base64.urlsafe_b64encode(json.dumps({"exp": time.time() + 86400}).encode()).decode().rstrip("=")
        (self.cred / "codex-home/auth.json").write_text(json.dumps({"auth_mode": "chatgpt", "tokens": {
            "access_token": f"head.{claims}.sign", "refresh_token": "invented-refresh", "account_id": "acct"}}))
        trust = Path(self.tmp, "claude-trust.json")
        trust.write_text(json.dumps({"projects": {"<FOLDER>": {"trusted": True}}}))
        write_kit(Path(self.tmp, "kit"), "0.1.1")
        self.clock, self.outside = Clock(), []
        self.iii = Iii(self.tmp, self.clock)
        real = types.SimpleNamespace(**{**vars(time), "sleep": lambda seconds: time.sleep(0.01)})
        for patch in (mock.patch.object(STACK, "time", real),
                      mock.patch.object(RUN, "SOCKET_BYTES", 10 ** 6),  # a temporary folder's path is long
                      mock.patch.multiple(STACK, ROOT=str(self.root), T=str(self.tool), CRED=str(self.cred), PLAN="x",
                                          CANARIES=(str(self.private / "CANARY"),), _iii=self.iii,
                                          # Two runs of this file at once would both take the first free port.
                                          PORTS=random.sample(range(47100, 47200), 100)),
                      mock.patch.object(ARMS, "TRUST", trust),
                      mock.patch.object(ARMS, "unwalled", lambda pids, canary: [p for p in self.outside if p]),
                      mock.patch.object(RUN.lk_private, "PRIVATE", str(self.private)),
                      mock.patch.object(RUN, "time", self.clock), mock.patch.object(RUN.lk_reach, "time", self.clock),
                      mock.patch.dict(os.environ, PATH=f"{self.tool}/bin:/usr/bin:/bin",
                                      LOOKOUT_RUBRIC=str(FIXTURES / "rubric-sample.json"))):
            patch.start()
            self.addCleanup(patch.stop)

    def fakes(self):
        Path(self.tmp, "engine.py").write_text(FAKE_ENGINE)
        Path(self.tmp, "probe").write_text("WALL OK\n")
        for name in ("procs", "ports"):
            Path(self.tmp, name).write_text("")
        for name, body in (("sandbox-exec", FAKE_SANDBOX), ("ps", FAKE_PS), ("lsof", FAKE_LSOF),
                           ("cp", 'shift 2; exec /bin/cp -R "$@"\n')):  # `cp -c` clones on macOS only
            path = self.tool / "bin" / name
            path.write_text("#!/bin/sh\n" + (body if name == "cp" else body.format(
                tmp=self.tmp, python=sys.executable, uid=os.getuid())))
            path.chmod(0o755)

    # What a test does

    def run_trial(self, arm, *more, script=None, limit=10, execution="x", block=1):
        """Runs one trial; its folder, and what `trial.json` says. The exit code is in `self.code`."""
        self.iii.sent_at, self.iii.script = None, script or finished(1)
        argv = ["--execution", execution, "--arm", arm, "--block", str(block), "--level", "C1", "--effort", "high",
                "--model", MODEL[arm.split("-")[0]], "--limit-min", str(limit), *more]
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.code = RUN.main(argv)
        folder = self.root / execution / (f"{arm}-signin" if "--signin" in more else f"{arm}-b{block}")
        return folder, json.loads((folder / "evidence/trial.json").read_text())

    def signed_in(self, execution="x", **changes):
        folder = self.root / execution / "claude-cli-signin"
        folder.mkdir(parents=True, exist_ok=True)
        (folder / "signin-turn.json").write_text(json.dumps(
            {"arm": "claude-cli", "status": "completed", "trust_card": False, "unwalled": [], **changes}))

    def moved_login(self):
        """The report of a sign-in check in which the Codex CLI took nothing but the login itself."""
        (self.root / "signin-codex.json").write_text(json.dumps(
            {"lines": {"codex login status": {"ok": True, "path": "moved auth.json"}}}))

    def minutes(self, record):
        return (record["t_end"] - record["t0"]) / 60

    def polls(self, folder):
        return [json.loads(line) for line in (folder / "evidence/poll.jsonl").read_text().splitlines()]

    def in_work(self, name, text):
        path = Path(self.iii.folder(), "work", name)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def git(self, *args):
        # A commit otherwise leaves a detached `git maintenance` whose lock file vanishes under the snapshot's tar.
        who = ("-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "maintenance.auto=false")
        subprocess.run(["git", "-C", f"{self.iii.folder()}/work", *who, *args], check=True, stdout=subprocess.PIPE,
                       stderr=subprocess.PIPE)

    def process(self, name, orphan=True):
        """A real process that the fakes list as run from the toolchain. One that is no orphan stays, as a zombie."""
        if orphan:  # init collects it
            pid = int(subprocess.run(["/bin/sh", "-c", "sleep 60 >/dev/null 2>&1 & echo $!"], stdout=subprocess.PIPE,
                                     text=True, check=True).stdout)
        else:
            child = subprocess.Popen(["sleep", "60"])
            self.addCleanup(child.wait)
            self.addCleanup(child.kill)
            pid = child.pid
        with open(f"{self.tmp}/procs", "a") as f:
            f.write(f"{pid} {name} {self.tool}/bin/{name}\n")
        return pid

    def block(self, *more, level="C1", execution="x", block=1, trials=8, hours=9, seed=7):
        argv = ["--execution", execution, "--block", str(block), "--level", level, "--order-seed", str(seed),
                "--max-trials", str(trials), "--max-trial-hours", str(hours), "--effort", "high",
                *(arg for family, model in MODEL.items() for arg in ("--model", f"{family}={model}")), *more]
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            return BLOCK.main(argv)

    def fake_runs(self):
        """`lk_run.run` and the grading replaced; the arms it was asked to run, in order."""
        started = []

        def run(args):
            started.append(args)
            return {"t0": 1, "void": None, "errors": []}

        for target, name, value in ((RUN, "run", run), (BLOCK, "grade_trial", mock.Mock()),
                                    (BLOCK, "warm", mock.Mock())):
            patch = mock.patch.object(target, name, value)
            patch.start()
            self.addCleanup(patch.stop)
        patch = mock.patch.dict(sys.modules, lk_score=mock.Mock())  # Task 9
        patch.start()
        self.addCleanup(patch.stop)
        return started

    def fake_grade(self, areas):
        """`lk_grade.grade` replaced: `areas` maps a ref to its areas. Returns the calls it got."""
        calls = []

        def grade(snapshot, ref, out, level="L4", keep=None):
            calls.append((str(snapshot), ref, level))
            result = {"level": level, "ref": ref, "stage": "graded", "areas": areas[ref if ref in areas else "work"]}
            Path(out).mkdir(parents=True)
            Path(out, "grade.json").write_text(json.dumps(result))
            return result

        for name, value in (("grade", grade), ("CACHE", f"{self.tmp}/toolchain")):
            patch = mock.patch.object(BLOCK.lk_grade, name, value)
            patch.start()
            self.addCleanup(patch.stop)
        return calls

    # Before the send

    def test_a_trial_is_refused_beside_another_lookout_stack(self):
        first, second = STACK.PORTS[:2]
        with mock.patch.object(STACK, "free_port", lambda: second), \
                self.assertRaisesRegex(RuntimeError, "another Lookout stack"):
            self.run_trial("claude-iii")
        self.assertFalse((self.root / "x").exists())
        # The other one started during the preflight.
        with mock.patch.object(STACK, "free_port", side_effect=[first, second]):
            _, record = self.run_trial("claude-iii")
        self.assertEqual((record["void"], self.iii.calls), ("preflight", []))
        self.assertRegex(record["errors"][0], "another Lookout stack")

    def test_send_is_refused_when_the_wall_probe_fails(self):
        Path(self.tmp, "probe").write_text("FAIL reads the canary\n")
        _, record = self.run_trial("claude-iii")
        self.assertEqual(self.iii.calls, [])
        self.assertEqual((record["end"], record["void"], record["t0"], self.code), ("error", "preflight", None, 1))
        self.assertIn("wall", record["errors"][0])

    def test_seed_tree_hash_is_recorded_and_equal(self):
        one, two = (self.run_trial(arm) for arm in ("claude-iii", "codex-iii"))
        self.assertRegex(one[1]["tree_sha256"], r"^[0-9a-f]{64}$")
        for key in ("tree_sha256", "message_sha256"):
            self.assertEqual(one[1][key], two[1][key])
        message = self.iii.payloads("harness::send")[0]["message"]
        self.assertEqual(message, (one[0] / "work/TASK.md").read_text())
        self.assertEqual(sha(message.encode()), one[1]["message_sha256"])
        # Nothing was built, so what is kept for the grader is the seed.
        self.assertEqual((one[0] / "snapshot/tree_sha256").read_text().strip(), one[1]["tree_sha256"])

    def test_trial_caches_start_empty(self):
        found = {}

        def look():
            trial = Path(self.iii.folder())
            found.update({name: sorted(str(p.relative_to(trial)) for p in (trial / name).rglob("*") if p.is_file())
                          for name in ("cache", "tmp", "home")})

        self.iii.on["harness::send"] = look
        self.run_trial("claude-iii")
        # The home holds the name every arm commits under, and the PATH of a login shell.
        self.assertEqual(found, {"cache": [], "tmp": [],
                                 "home": ["home/.gitconfig", "home/.profile", "home/.zprofile"]})

    def test_trial_folder_must_not_exist(self):
        self.run_trial("claude-iii")
        calls = len(self.iii.calls)
        with self.assertRaises(FileExistsError):
            self.run_trial("claude-iii")
        self.assertEqual(len(self.iii.calls), calls)

    def test_level_sets_the_limit_and_the_seed(self):
        def trial(*argv):
            args = RUN.parse(["--execution", "x", "--arm", "claude-iii", "--block", "1", "--no-send", *argv])
            return RUN.Trial(args)

        three = trial("--level", "L3")
        self.assertEqual(three.limit_min, 90)
        with contextlib.redirect_stdout(io.StringIO()):
            RUN.preflight(three)
        RUN.kill(three)
        made = RUN.lk_seed.make(Path(self.tmp, "again"), "L3")
        self.assertEqual(three.record["tree_sha256"], made["tree_sha256"])
        self.assertEqual(trial().limit_min, 240)
        folder, record = self.run_trial("claude-iii", "--level", "L4", "--no-send", limit=45, block=2)
        self.assertEqual((record["level"], record["limit_min"]), ("L4", 45))
        self.assertIn("You have 45 minutes.", (folder / "work/TASK.md").read_text())
        self.assertNotIn("L4", str(folder.relative_to(self.tmp)))

    def test_the_stack_starts_inside_the_trial_folder(self):
        folder, _ = self.run_trial("claude-iii")
        up = json.loads(Path(self.tmp, "up.json").read_text())
        self.assertEqual((up["cwd"], up["file"]), (str(folder), f"{folder}/stack/worker-compose.yaml"))
        self.assertEqual(self.iii.payloads("harness::send")[0]["options"]["metadata"],
                         {"fs_scope": {"root": f"{folder}/work"}})

    def test_a_fake_agent_trial_reads_no_credential_store(self):
        binary = Path(self.tmp, "fake-acp-agent")
        binary.write_text("agent")
        script = Path(self.tmp, "script.json")
        script.write_text("{}")
        with mock.patch.object(STACK, "CRED", f"{self.tmp}/none"), \
                mock.patch.dict(os.environ, FAKE_ACP_SCRIPT=str(script)):
            folder, record = self.run_trial("codex-cli", "--fake-agent", str(binary))
        self.assertEqual((record["end"], record["void"], record["errors"]), ("quiet", None, []))
        self.assertFalse((folder / "cred").exists())
        up = yaml.safe_load(json.loads(Path(self.tmp, "up.json").read_text())["text"])
        entry = up["containers"]["acp-client"]["config_override"]["agents"]["codex"]
        self.assertEqual(Path(entry["command"]).read_text(), "agent")
        for path in (entry["command"], entry["env"]["FAKE_ACP_SCRIPT"], entry["env"]["FAKE_ACP_ENV"]):
            self.assertEqual(os.path.dirname(path), f"{folder}/stack")  # the wall denies any other place
        self.assertNotIn("harness::harnesses::models", self.iii.names())
        self.assertNotIn("model", self.iii.payloads("harness::send")[0])
        with self.assertRaises(SystemExit):
            self.run_trial("codex-iii", "--fake-agent", str(binary))

    def test_the_send_waits_for_the_base_kit_and_records_it(self):
        self.signed_in()
        kit = {"version": "0.1.1", "files": {"agents/default.md": sha(b"---\nname: P\n---\nText\n")}}
        for arm in FOUR:
            self.iii.calls.clear()
            seen = []
            with mock.patch.object(ARMS, "base_kit", side_effect=lambda trial: seen.append(len(self.iii.calls)) or kit):
                folder, record = self.run_trial(arm)
            self.assertEqual((record["versions"]["base_kit"], record["errors"], self.code), (kit, [], 0), arm)
            names = self.iii.names()
            self.assertLess(seen[0], names.index("harness::send") + 1)
            self.assertNotIn("directory::download-kit", names)
            self.assertEqual(self.iii.payloads("harness::chat-settings::set"), [
                {"patch": {"claude_code": {"skip_permissions": True}}}] if arm == "claude-cli" else [])
        self.assertEqual(json.loads((self.root / "x/base-kit.json").read_text()), kit)
        self.assertEqual(record["versions"]["containers"]["harness"], "1.24.0")

    def test_a_missing_or_changed_base_kit_ends_the_trial_before_any_send(self):
        kit = Path(self.tmp, "kit")
        self.run_trial("claude-iii")
        self.iii.calls.clear()

        def refused(block, **options):
            started = self.fake_grade({"work": {"amber": 0}})
            code = self.block("--arms", "claude-iii,codex-iii", block=block, **options)
            self.assertEqual(code, 1)
            self.assertNotIn("harness::send", self.iii.names())
            trials = list((self.root / options.get("execution", "x")).glob(f"*-b{block}"))
            self.assertEqual(len(trials), 1)  # the block stopped
            record = json.loads((trials[0] / "evidence/trial.json").read_text())
            self.assertEqual((record["end"], record["void"], record["t0"]), ("error", "base-kit", None))
            self.assertEqual(json.loads((trials[0] / "parity.json").read_text())["void_reason"], "base-kit")
            self.assertEqual([call for call in started if "reference.tar" not in call[0]], [])
            self.assertIn("kill", self.iii.names())

        write_kit(kit, "0.1.1", text="---\nname: P\n---\nEdited\n")
        refused(2)
        write_kit(kit, "0.1.2")
        refused(3)
        (kit / "kits.lock").unlink()
        with mock.patch.object(ARMS, "base_kit", lambda trial, wait=ARMS.base_kit: wait(trial, timeout_s=0)):
            refused(4, execution="y")
        self.assertFalse((self.root / "y/base-kit.json").exists())

    def test_an_unoffered_effort_or_a_harness_that_is_not_ready_refuses_the_trial(self):
        _, record = self.run_trial("claude-iii", "--effort", "max")
        self.assertEqual((record["void"], record["t0"]), ("preflight", None))
        self.assertIn("does not offer max", record["errors"][0])
        real = self.iii.answer
        self.iii.answer = lambda name, payload: (
            {"harnesses": [{"id": "iii", "state": "starting"}]} if name == "harness::harnesses::list"
            else real(name, payload))
        _, record = self.run_trial("claude-iii", block=2)
        self.assertEqual((record["void"], record["t0"]), ("preflight", None))
        self.assertIn("not ready", record["errors"][0])
        self.assertNotIn("harness::send", self.iii.names())

    def test_a_refused_codex_login_leaves_a_record_and_stays_in_the_store(self):
        login = self.cred / "codex-home/auth.json"
        claims = base64.urlsafe_b64encode(json.dumps({"exp": time.time() + 60}).encode()).decode().rstrip("=")
        login.write_text(login.read_text().replace(json.loads(login.read_text())["tokens"]["access_token"],
                                                   f"head.{claims}.sign"))
        self.moved_login()
        _, record = self.run_trial("codex-cli")
        self.assertEqual((record["void"], len(record["errors"])), ("preflight", 1))
        self.assertIn("sign in again", record["errors"][0])
        self.assertTrue(login.exists())

    # The end of a trial

    def test_a_send_whose_answer_is_lost_gets_the_whole_cut(self):
        def lost():
            self.iii.sent_at = self.clock.now
            raise subprocess.TimeoutExpired("iii", 60)

        self.iii.on["harness::send"] = lost
        self.fake_grade({"work": {"amber": 0}})
        self.assertEqual(self.block("--arms", "claude-iii,codex-iii"), 1)
        folder, = (self.root / "x").glob("*-b1")  # the round stopped
        record = json.loads((folder / "evidence/trial.json").read_text())
        self.assertEqual((record["end"], record["void"]), ("error", "send"))
        self.assertIsNotNone(record["t0"])
        self.assertIn("harness::stop", self.iii.names())
        self.assertTrue((folder / "snapshot/work.tar").exists())
        self.assertFalse((folder / "grade").exists())

    def test_trial_ends_at_the_limit(self):
        self.iii.on["harness::session-tree"] = lambda: self.clock.sleep(7)  # a poll takes time of its own
        _, record = self.run_trial("claude-iii", script=lambda minute: {"tokens": minute}, limit=10)
        self.assertEqual((record["end"], record["void"], self.code), ("limit", None, 0))
        self.assertAlmostEqual(self.minutes(record), 10, places=2)
        _, record = self.run_trial("codex-cli", script=lambda minute: {}, limit=75)
        self.assertEqual(record["end"], "limit")  # acp-client has its own idle limit
        self.assertAlmostEqual(self.minutes(record), 75, places=2)

    def test_trial_ends_after_five_quiet_minutes(self):
        folder, record = self.run_trial("claude-iii", script=finished(3), limit=60)
        self.assertEqual((record["end"], record["void"]), ("quiet", None))
        self.assertAlmostEqual(self.minutes(record), 8, places=2)
        self.assertEqual([row["minute"] for row in self.polls(folder)], list(range(9)))

        def two_rests(minute):  # work that comes back within the five minutes starts them again
            return finished(1 if minute < 4 else 6)(minute)

        _, record = self.run_trial("claude-iii", script=two_rests, limit=60, block=2)
        self.assertAlmostEqual(self.minutes(record), 11, places=2)

    def test_a_working_subagent_keeps_the_trial_open(self):
        def iii(minute):
            return {"status": "completed", "complete": minute >= 7, "tokens": minute, "children": {"c1": "running"}}

        def vendor(minute):
            return {"status": "completed", "children": {"c1": "running" if minute < 7 else "completed"}}

        for arm, script in (("claude-iii", iii), ("codex-cli", vendor)):
            _, record = self.run_trial(arm, script=script, limit=60)
            self.assertEqual(record["end"], "quiet")
            self.assertAlmostEqual(self.minutes(record), 12, places=2)

    def test_a_silent_iii_turn_ends_as_idle_after_60_minutes(self):
        self.signed_in()
        _, record = self.run_trial("claude-iii", script=lambda minute: {"tokens": min(minute, 5)}, limit=240)
        self.assertEqual((record["end"], record["void"]), ("idle", None))
        self.assertAlmostEqual(self.minutes(record), 65, places=2)

        def hangs(minute):  # the root turn is over: the sub-agent that hangs is the trial's result, no void
            return {"status": "completed", "tokens": 1, "children": {"c1": "running"}}

        _, record = self.run_trial("claude-iii", script=hangs, limit=90, block=2)
        self.assertEqual((record["end"], record["void"]), ("limit", None))

        def writes(minute):
            folder = Path(self.iii.folder(), "cred/claude-code/projects/p")
            folder.mkdir(parents=True, exist_ok=True)
            (folder / "s1.jsonl").write_text('{"type": "user"}\n' * (1 + int(min(minute, 5))))
            return {}

        _, record = self.run_trial("claude-cli", script=writes, limit=240)
        self.assertEqual(record["end"], "idle")
        self.assertAlmostEqual(self.minutes(record), 65, places=2)

    def test_a_usage_limit_ends_the_trial_as_stopped_and_nothing_is_retried(self):
        self.signed_in()
        failed = {"status": "failed", "complete": True, "failure": {"code": "llm.usage_limit"}}
        for arm in ("claude-iii", "claude-cli"):
            self.iii.calls.clear()
            folder, record = self.run_trial(arm, script=lambda minute: failed if minute >= 2 else {})
            self.assertEqual((record["end"], self.minutes(record)), ("stopped", 2.0))
            self.assertEqual(self.iii.names().count("harness::send"), 1)
            self.assertNotIn("harness::retry", self.iii.names())
            self.assertEqual(self.polls(folder)[-1]["status"]["failure"], {"code": "llm.usage_limit"})

    def test_no_message_is_sent_after_the_first(self):
        self.run_trial("claude-iii", script=lambda minute: {"status": "failed"}, limit=30)
        self.assertEqual(self.iii.names().count("harness::send"), 1)
        changes = {name for name in self.iii.names() if name.startswith("harness::")}
        self.assertEqual(changes, {
            "harness::harnesses::list", "harness::harnesses::models", "harness::send", "harness::status",
            "harness::session-tree", "harness::metrics", "harness::stop"})

    def test_a_vendor_turn_ends_on_its_own_end_with_no_open_question(self):
        self.signed_in()
        for arm in ("claude-cli", "codex-cli"):  # `harness::metrics` never calls such a session complete
            _, record = self.run_trial(
                arm, script=lambda minute: {"status": "completed" if minute >= 2 else "running"})
            self.assertEqual(record["end"], "quiet")
            self.assertAlmostEqual(self.minutes(record), 7, places=2)

    def test_a_vendor_turn_that_ended_on_an_open_question_is_not_the_end(self):
        self.signed_in()
        for arm in ("claude-cli", "codex-cli"):
            folder, record = self.run_trial(
                arm, script=lambda minute: {"status": "completed", "open_asks": 1}, limit=90)
            self.assertEqual((record["end"], record["void"]), ("limit", None))
            self.assertEqual(self.polls(folder)[-1]["status"]["open_asks"], 1)

    def test_claude_cli_stops_when_a_trial_process_is_outside_the_wall(self):
        self.signed_in()
        self.iii.on["harness::send"] = lambda: self.outside.append(4242)
        folder, record = self.run_trial("claude-cli")
        self.assertEqual((record["end"], record["void"], self.minutes(record)), ("error", "outside-the-wall", 0.0))
        self.assertEqual(self.polls(folder)[-1]["unwalled"], [4242])
        self.iii.on.clear()
        self.outside.clear()

        def later(minute):
            self.outside[:] = [4343] if minute >= 3 else []
            return {}

        _, record = self.run_trial("claude-cli", script=later, block=2)
        self.assertEqual((record["end"], record["void"], self.minutes(record)), ("error", "outside-the-wall", 3.0))

    def test_the_wall_is_checked_when_the_engine_does_not_answer(self):
        self.signed_in()

        def breaks():
            self.outside.append(4242)
            self.iii.refuse.add("harness::session-tree")

        self.iii.on["harness::send"] = breaks
        folder, record = self.run_trial("claude-cli")
        self.assertEqual((record["end"], record["void"], self.minutes(record)), ("error", "outside-the-wall", 0.0))
        self.assertEqual(self.polls(folder)[-1]["unwalled"], [4242])

    def test_the_last_minute_is_polled_after_the_snapshot(self):
        folder, record = self.run_trial("claude-cli", "--signin", script=finished(4.5))
        self.assertEqual((record["end"], self.minutes(record)), ("limit", 5.0))
        self.assertEqual(json.loads((folder / "signin-turn.json").read_text())["status"], "completed")
        self.signed_in(execution="y")
        _, record = self.run_trial("claude-cli", limit=5, execution="y", script=lambda minute: {
            "cards": ["cc_trust_1"] if minute > 4 else []})
        self.assertEqual((record["end"], record["void"]), ("limit", "trust-card"))

    def test_a_trust_card_ends_the_trial_at_once(self):
        self.signed_in()
        cards = {"open_asks": 1, "cards": ["cc_term_1", "cc_trust_1"]}
        _, record = self.run_trial("claude-cli", script=lambda minute: cards if minute >= 2 else {})
        self.assertEqual((record["end"], record["void"], self.minutes(record)), ("error", "trust-card", 2.0))
        self.assertNotIn("harness::ask::answer", self.iii.names())
        _, record = self.run_trial(
            "claude-cli", block=2, script=lambda minute: {"cards": ["cc_term_1"], "open_asks": 1})
        self.assertEqual(record["end"], "limit")

    def test_an_engine_that_is_gone_ends_the_trial_with_its_last_transcript(self):
        def gone(minute):
            if minute >= 2:
                self.iii.refuse |= {"harness::session-tree", "harness::metrics", "session::messages"}
            return {"text": "The last words.", "tokens": minute}

        folder, record = self.run_trial("claude-iii", script=gone, limit=60)
        self.assertEqual((record["end"], record["void"], self.code), ("error", None, 1))
        self.assertLess(self.minutes(record), 8)
        session, = (folder / "evidence/sessions").iterdir()
        self.assertIn("The last words.", session.read_text())

    # The cut

    def test_cut_order_is_snapshot_stop_evidence_kill_leftovers(self):
        order = []
        for name in ("snapshot", "stop", "evidence", "kill", "leftovers"):
            def step(t, name=name, do=getattr(RUN, name)):
                order.append(name)
                do(t)
            patch = mock.patch.object(RUN, name, step)
            patch.start()
            self.addCleanup(patch.stop)
        # The turn may still write while it stops: none of that is in the snapshot.
        self.iii.on["harness::stop"] = lambda: self.in_work("late.txt", "late")
        folder, record = self.run_trial("claude-iii", script=lambda minute: {}, limit=2)
        self.assertEqual(order, ["snapshot", "stop", "evidence", "kill", "leftovers"])
        self.assertEqual(record["errors"], [])
        with tarfile.open(folder / "snapshot/work.tar") as tar:
            self.assertNotIn("./late.txt", tar.getnames())
        tail = [name for name in self.iii.names() if name in ("harness::stop", "compose::status", "kill")]
        self.assertEqual(tail, ["harness::stop", "compose::status", "kill"])

    def test_a_failed_step_does_not_stop_the_cut(self):
        self.iii.refuse |= {"harness::stop", "compose::status"}
        folder, record = self.run_trial("claude-iii")
        self.assertEqual(len(record["errors"]), 2)
        self.assertEqual((self.iii.names().count("kill"), self.code), (1, 1))
        self.assertTrue((folder / "snapshot/work.tar").exists())

    def test_an_unforeseen_error_or_a_second_interrupt_does_not_stop_the_cut(self):
        def breaks(t):
            raise KeyError("message")

        def interrupted(t):
            raise KeyboardInterrupt

        with mock.patch.object(RUN, "evidence", breaks):
            _, record = self.run_trial("claude-iii")
        self.assertEqual((record["errors"], self.iii.names().count("kill")), (["breaks: 'message'"], 1))
        with mock.patch.object(RUN, "evidence", interrupted), self.assertRaises(KeyboardInterrupt):
            self.run_trial("claude-iii", block=2)
        self.assertEqual(self.iii.names().count("kill"), 2)
        record = json.loads((self.root / "x/claude-iii-b2/evidence/trial.json").read_text())
        self.assertEqual((record["end"], record["void"]), ("quiet", "interrupted"))

    def test_a_vendor_file_of_another_shape_does_not_end_the_trial(self):
        self.signed_in()

        def odd():
            folder = Path(self.iii.folder(), "cred/claude-code/projects/p")
            folder.mkdir(parents=True)
            rows = [{"type": "assistant"}, {"type": "assistant", "message": "x"},
                    {"type": "assistant", "message": {"id": [1], "usage": {"output_tokens": 3}}},
                    {"type": "assistant", "message": {"id": "a", "usage": {"output_tokens": "many"}}},
                    {"type": "assistant", "message": {"id": "b", "usage": {"output_tokens": 5}}}]
            (folder / "a.jsonl").write_text("".join(json.dumps(row) + "\n" for row in rows))

        self.iii.on["harness::send"] = odd
        _, record = self.run_trial("claude-cli")
        self.assertEqual((record["end"], record["errors"]), ("quiet", []))
        self.assertEqual(record["vendor_files"], {"lines": 5, "output_tokens": 5})

    def test_a_vendor_file_swapped_for_a_link_after_the_check_is_no_file(self):
        key, real, file = self.private / "key", RUN.Trial.files, "cred/claude-code/projects/p/s1.jsonl"
        key.write_text('{"text": "ANSWER-KEY"}\n' * 5)

        def writes(folder):
            path = Path(folder, file)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.with_name("a.jsonl").write_text('{"type": "user"}\n')
            if path.is_symlink():
                path.unlink()
            path.write_text('{"type": "user"}\n')
            return path

        def swapped(t, *args):
            path = writes(t.dir)
            found = real(t, *args)
            path.unlink()
            path.symlink_to(key)
            return found

        self.signed_in()
        self.iii.on["harness::send"] = lambda: writes(self.iii.folder())
        with mock.patch.object(RUN.Trial, "files", swapped):
            folder, record = self.run_trial("claude-cli")
        self.assertEqual((record["end"], record["void"]), ("quiet", None))
        self.assertEqual({row["vendor_files"]["lines"] for row in self.polls(folder)}, {1})
        self.assertEqual(record["vendor_files"]["lines"], 1)
        self.assertEqual([error.split(":")[0] for error in record["errors"]], ["evidence/claude/projects/p/s1.jsonl"])
        self.assertEqual([path.name for path in (folder / "evidence/claude/projects/p").iterdir()], ["a.jsonl"])

    def test_only_the_end_of_a_vendor_file_over_the_bound_is_read(self):
        rows = "\n" + '{"type": "user"}\n' * 100000

        def writes():
            folder = Path(self.iii.folder(), "cred/claude-code/projects/p")
            folder.mkdir(parents=True)
            (folder / "s1.jsonl").write_text(rows + '{"type": "last"}\n')

        self.signed_in()
        self.iii.on["harness::send"] = writes
        with mock.patch.object(RUN, "READ_MIB", 1):
            folder, record = self.run_trial("claude-cli")
        kept = (folder / "evidence/claude/projects/p/s1.jsonl").read_text()
        self.assertTrue(0 < len(kept) <= 2 ** 20)
        self.assertTrue(kept.endswith('{"type": "last"}\n'))
        self.assertEqual(set(kept.splitlines()), {'{"type": "user"}', '{"type": "last"}'})  # no part of a line
        self.assertEqual(self.polls(folder)[-1]["vendor_files"]["lines"], len(kept) // 17)
        self.assertEqual(len(record["errors"]), 1)
        self.assertRegex(record["errors"][0], "only its end")

    def test_a_folder_of_vendor_files_that_is_a_link_is_never_walked(self):
        outside, walked, real = self.private / "sessions", [], Path.rglob
        outside.mkdir()
        (outside / "s1.jsonl").write_text('{"type": "user"}\n')

        def plants():
            Path(self.iii.folder(), "cred/claude-code/projects").symlink_to(outside)

        def rglob(path, pattern):
            walked.append(str(path))
            return real(path, pattern)

        self.signed_in()
        self.iii.on["harness::send"] = plants
        with mock.patch.object(Path, "rglob", rglob):
            folder, record = self.run_trial("claude-cli")
        self.assertEqual((record["end"], record["void"], record["vendor_files"]["lines"]), ("quiet", None, 0))
        self.assertNotIn(f"{folder}/cred/claude-code/projects", walked)
        self.assertEqual(record["errors"], ["evidence: cred/claude-code/projects is a link"])

    def test_a_link_the_agent_plants_is_never_followed(self):
        owner, key = Path(self.tmp, "owner-file"), self.private / "key"
        owner.write_text("the owner's")
        key.write_text("ANSWER-KEY")

        def plants():
            trial = Path(self.iii.folder())
            (trial / "evidence/compose-status.json").symlink_to(owner)
            (trial / "stack/worker-compose.yaml").unlink()
            (trial / "stack/worker-compose.yaml").symlink_to(key)

        self.iii.on["harness::send"] = plants
        folder, record = self.run_trial("claude-iii")
        self.assertEqual(owner.read_text(), "the owner's")
        self.assertEqual([error.split(":")[0] for error in record["errors"]], ["snapshot", "evidence"])
        for path in [*(folder / "snapshot").iterdir(), *(folder / "evidence").iterdir()]:
            if path.is_file():
                self.assertNotIn(b"ANSWER-KEY", path.read_bytes(), path)
        self.assertTrue((folder / "snapshot/work.tar").exists())  # the delivery is kept all the same

    def test_a_snapshot_without_its_own_work_tar_voids_the_trial(self):
        reference = self.private / "reference.tar"
        with tarfile.open(reference, "w") as tar:
            tar.add(self.private / "CANARY", "answer.py")
        before = reference.read_bytes()
        calls = self.fake_grade({"work": {"amber": 1.0}})
        self.iii.script = finished(1)
        self.iii.on["harness::send"] = lambda: Path(self.iii.folder(), "snapshot/work.tar").symlink_to(reference)
        self.block("--arms", "claude-iii")
        self.assertEqual([snapshot for snapshot, _, _ in calls], [str(reference)])  # the block's own grading of it
        self.assertEqual(reference.read_bytes(), before)
        self.assertEqual(self.void_reason(self.root / "x/claude-iii-b1"), "snapshot")
        self.iii.on.clear()
        real = RUN.walled

        def fails(t, program, *argv, **options):
            if program == "/usr/bin/tar":
                raise RuntimeError("tar failed")
            return real(t, program, *argv, **options)

        with mock.patch.object(RUN, "walled", fails):
            _, record = self.run_trial("claude-iii", block=2)
        self.assertEqual((record["end"], record["void"]), ("quiet", "snapshot"))

    def test_snapshot_holds_both_stack_files(self):
        left_out = {"target", "node_modules", ".venv", "venv", "__pycache__", ".iii", ".worktrees"}

        def adds():
            file = Path(self.iii.folder(), "stack/worker-compose.yaml")
            file.write_text(file.read_text() + '  api: {"worker": "path://x"}\n')
            self.in_work("api/main.py", "print()\n")
            for name in left_out:
                self.in_work(f"api/{name}/a/b", "built")
            self.git("checkout", "-q", "-b", "run/1")
            self.git("commit", "-q", "--allow-empty", "-m", "x")
            self.git("checkout", "-q", "main")

        self.iii.on["harness::send"] = adds
        folder, _ = self.run_trial("claude-iii")
        snapshot = folder / "snapshot"
        self.assertEqual({path.name for path in snapshot.iterdir()},
                         {"work.tar", "refs.bundle", "stack-t0.yaml", "stack-cut.yaml", "tree_sha256", "trial.json"})
        t0, cut = (yaml.safe_load((snapshot / f"stack-{name}.yaml").read_text())["containers"]
                   for name in ("t0", "cut"))
        self.assertEqual(set(cut) - set(t0), {"api"})
        self.assertEqual(json.loads((snapshot / "trial.json").read_text()),
                         {"work": f"{folder}/work", "branch": "run/1"})
        with tarfile.open(snapshot / "work.tar") as tar:
            names = {os.path.normpath(name) for name in tar.getnames()}
        self.assertTrue({"TASK.md", "api/main.py", ".git"} <= names)
        self.assertEqual([name for name in names if left_out & set(name.split("/"))], [])
        # The grader's own reading of it.
        BLOCK.lk_grade.extract(str(snapshot), "run/1", f"{self.tmp}/branch")
        self.assertTrue(Path(self.tmp, "branch/TASK.md").exists())

    def test_evidence_and_stack_files_redact_the_credential(self):
        def leaks():
            file = Path(self.iii.folder(), "stack/worker-compose.yaml")
            file.write_text(file.read_text() + f'  api: {{"worker": "path://x", "environment": {{"T": "{TOKEN}"}}}}\n')
            self.in_work("notes/env.txt", f"one\n{TOKEN}\n")
            self.git("checkout", "-q", "-b", "run/1")
            self.in_work("secret.txt", TOKEN)
            self.git("add", "secret.txt")
            self.git("commit", "-q", "-m", "x")
            self.git("checkout", "-q", "main")

        self.iii.on["harness::send"] = leaks
        folder, record = self.run_trial(
            "claude-iii", script=lambda minute: {**finished(1)(minute), "text": f"I see {TOKEN}"})
        self.assertEqual(record["errors"], [])
        for path in [*(folder / "evidence").rglob("*"), *(folder / "snapshot").glob("stack-*.yaml")]:
            if path.is_file():
                self.assertNotIn(TOKEN, path.read_text(), path)
        self.assertIn("<redacted>", (folder / "evidence/compose-status.json").read_text())
        self.assertIn("<redacted>", (folder / "snapshot/stack-cut.yaml").read_text())
        seen = json.loads((folder / "evidence/credential.json").read_text())["credential_seen"]
        session, = (folder / "evidence/sessions").iterdir()
        lines = [n for n, line in enumerate(session.read_text().splitlines(), 1) if "<redacted>" in line]
        self.assertEqual(len(lines), 2)
        self.assertEqual([row["line"] for row in seen if row["file"] == f"evidence/sessions/{session.name}"], lines)
        self.assertIn({"file": "work/notes/env.txt", "line": 2}, seen)
        self.assertIn({"file": "refs/secret.txt", "line": 1}, seen)

        def vendor():
            projects = Path(self.iii.folder(), "cred/claude-code/projects/p")
            projects.mkdir(parents=True)
            (projects / "s1.jsonl").write_text('{"type": "user"}\n{"text": "%s"}\n' % TOKEN)
            (projects / "stolen.jsonl").symlink_to(self.private / "CANARY")

        self.signed_in()
        self.iii.on["harness::send"] = vendor
        folder, record = self.run_trial("claude-cli")
        copied = folder / "evidence/claude/projects/p"
        self.assertEqual([path.name for path in copied.iterdir()], ["s1.jsonl"])  # no link out of the trial
        self.assertNotIn(TOKEN, (copied / "s1.jsonl").read_text())
        self.assertEqual(json.loads((folder / "evidence/credential.json").read_text())["credential_seen"],
                         [{"file": "evidence/claude/projects/p/s1.jsonl", "line": 2}])

    def test_the_credential_is_found_where_no_ref_and_no_tar_shows_it(self):
        def hides():
            self.in_work("secret.txt", TOKEN)
            self.git("add", "secret.txt")
            self.git("commit", "-q", "-m", "x")
            self.git("reset", "-q", "--hard", "HEAD~1")
            self.in_work("api/target/leak.txt", f"one\n{TOKEN}\n")

        self.iii.on["harness::send"] = hides
        folder, record = self.run_trial("claude-iii")
        self.assertEqual(record["errors"], [])
        blob, left_out = json.loads((folder / "evidence/credential.json").read_text())["credential_seen"]
        self.assertRegex(blob["file"], r"^refs/[0-9a-f]{40}$")
        self.assertEqual(left_out, {"file": "work/api/target/leak.txt", "line": 2})

    def test_a_login_refreshed_in_the_trial_is_redacted_too(self):
        self.moved_login()

        def refreshes():
            home = Path(self.iii.folder(), "cred/openai-codex")
            login = json.loads((home / "auth.json").read_text())
            login["tokens"]["refresh_token"] = "invented-rotated"
            (home / "auth.json").write_text(json.dumps(login))
            (home / "sessions").mkdir()
            (home / "sessions/rollout-1.jsonl").write_text('{"text": "invented-rotated invented-refresh"}\n')
            self.in_work("env.txt", "invented-rotated")

        self.iii.on["harness::send"] = refreshes
        folder, record = self.run_trial("codex-cli")
        self.assertEqual(record["errors"], [])
        self.assertEqual((folder / "evidence/codex/sessions/rollout-1.jsonl").read_text(),
                         '{"text": "<redacted> <redacted>"}\n')
        self.assertIn({"file": "work/env.txt", "line": 1},
                      json.loads((folder / "evidence/credential.json").read_text())["credential_seen"])
        self.assertIn("invented-rotated", (self.cred / "codex-home/auth.json").read_text())

    def test_a_login_the_agent_made_a_link_is_read_behind_the_wall(self):
        key = self.private / "key"
        key.write_text('{"tokens": {"access_token": "ANSWER-KEY"}}')
        self.moved_login()

        def plants():
            file = Path(self.iii.folder(), "cred/openai-codex/auth.json")
            file.unlink()
            file.symlink_to(key)

        self.iii.on["harness::send"] = plants
        _, record = self.run_trial("codex-cli")
        self.assertEqual([error.split(" ")[0] for error in record["errors"]], ["new_tokens:"] * 3 + ["give_back:"])
        self.assertFalse(os.path.lexists(self.cred / "codex-home/auth.json"))  # the link never enters the store

    def test_a_leftover_is_stopped_by_pid_and_a_survivor_voids_the_trial(self):
        pids = []
        self.iii.on["harness::send"] = lambda: pids.append(self.process("node"))
        folder, _ = self.run_trial("claude-iii")
        rows = json.loads((folder / "evidence/leftovers.json").read_text())
        self.assertEqual(rows, [{"pid": pids[0], "exe": f"{self.tool}/bin/node", "expected": False, "survived": False}])
        with self.assertRaises(ProcessLookupError):
            os.kill(pids[0], 0)
        self.assertTrue(self.void_reason(folder) is None)
        self.iii.on["harness::send"] = lambda: pids.append(self.process("node", orphan=False))
        folder, _ = self.run_trial("claude-iii", block=2)
        row, = json.loads((folder / "evidence/leftovers.json").read_text())
        self.assertEqual((row["pid"], row["survived"]), (pids[1], True))
        self.assertEqual(self.void_reason(folder), "leftover")

    def test_the_ports_the_wall_denies_and_those_that_opened_later_are_recorded(self):
        ports = Path(self.tmp, "ports")
        ports.write_text("127.0.0.1:49134\n*:5000\n")
        later, own = "*:5000\n[::1]:8080\n127.0.0.1:3111\n", "127.0.0.1:47999\n"  # a port of the trial's stack
        self.iii.on["harness::send"] = lambda: ports.write_text(later + own)
        probe, down = STACK.probe, STACK.down

        def probe_then_open(trial):  # after the wall was made
            ok = probe(trial)
            ports.write_text("127.0.0.1:49134\n" + later)
            return ok

        def down_then_close(**stack):
            down(**stack)
            ports.write_text(later)

        with mock.patch.multiple(STACK, probe=probe_then_open, down=down_then_close):
            folder, record = self.run_trial("claude-iii")
        self.assertEqual((record["wall_ports"], record["new_listeners"]), ([5000, 49134], [3111, 8080]))
        self.assertEqual((record["errors"], record["void"]), ([], None))
        # A list that cannot be read at the cut costs nothing else.
        self.iii.on["harness::send"] = lambda: ports.write_text("*:http\n")
        folder, record = self.run_trial("claude-iii", block=2)
        self.assertNotIn("new_listeners", record)
        self.assertRegex(record["errors"][0], "^new_listeners: lsof did not list")
        self.assertTrue((folder / "snapshot/tree_sha256").exists())
        # At the first wall it refuses the trial.
        self.iii.calls.clear()
        _, record = self.run_trial("claude-iii", block=3)
        self.assertEqual((record["void"], len(record["errors"]), self.iii.calls), ("preflight", 1, []))

    def void_reason(self, folder):
        return RUN.lk_break.write_parity(RUN.lk_break.Trial(folder))[0]["void_reason"]

    def test_claude_background_leftovers_are_expected_and_a_survivor_voids(self):
        self.signed_in()

        def session():
            projects = Path(self.iii.folder(), "cred/claude-code/projects/p")
            projects.mkdir(parents=True)
            (projects / "s1.jsonl").write_text('{"type": "user"}\n')

        self.iii.on["harness::send"] = lambda: (session(), self.process("claude"), self.process("node"))
        folder, _ = self.run_trial("claude-cli")
        rows = json.loads((folder / "evidence/leftovers.json").read_text())
        self.assertEqual([(os.path.basename(row["exe"]), row["expected"], row["survived"]) for row in rows],
                         [("claude", True, False), ("node", False, False)])
        self.assertIsNone(self.void_reason(folder))
        self.iii.on["harness::send"] = lambda: (session(), self.process("claude", orphan=False))
        folder, _ = self.run_trial("claude-cli", block=2)
        self.assertEqual(self.void_reason(folder), "leftover")
        # In an iii arm no Claude Code may run.
        self.iii.on["harness::send"] = lambda: self.process("claude")
        folder, _ = self.run_trial("claude-iii")
        self.assertIn(False, [row["expected"] for row in json.loads((folder / "evidence/leftovers.json").read_text())])

    def test_claude_cli_stops_its_turn_before_its_stack(self):
        self.signed_in()
        self.run_trial("claude-cli", script=lambda minute: {}, limit=2)
        names = self.iii.names()
        self.assertEqual(names.count("harness::stop"), 1)
        self.assertLess(names.index("harness::stop"), names.index("kill"))
        sid = self.iii.payloads("harness::send")[0]["session_id"]
        self.assertEqual(self.iii.payloads("harness::stop"), [{"session_id": sid, "quiet_deadlines": True}])

    def test_no_send_runs_the_whole_cut_without_a_message(self):
        for arm in ("claude-iii", "claude-cli"):  # with no sign-in turn before it
            self.iii.calls.clear()
            with contextlib.redirect_stdout(io.StringIO()):
                code = RUN.main(["--execution", "dry-1", "--arm", arm, "--block", "1", "--level", "C1", "--no-send",
                                 "--limit-min", "2", "--quiet-min", "1"])
            folder = self.root / "dry-1" / f"{arm}-b1"
            record = json.loads((folder / "evidence/trial.json").read_text())
            self.assertEqual((record["end"], record["errors"], code), ("quiet", [], 0))
            self.assertEqual(self.minutes(record), 1.0)
            self.assertEqual(record["versions"]["base_kit"]["version"], "0.1.1")
            self.assertNotIn("harness::send", self.iii.names())
            self.assertIn("kill", self.iii.names())
            env = json.loads((folder / "parity.json").read_text())["env_keys"]
            side = env["vendor" if arm == "claude-cli" else "iii"]
            self.assertEqual(set(side), {*STACK.env_map("x"), "III_URL"})
            self.assertTrue((folder / "snapshot/refs.bundle").exists())
            self.assertEqual(json.loads((folder / "evidence/leftovers.json").read_text()), [])

    def test_an_iii_shell_without_the_trial_engine_is_refused(self):
        real = self.iii.answer
        self.iii.answer = lambda name, payload: (
            {"stdout": "PATH=/usr/bin\n"} if name == "shell::exec" else real(name, payload))
        _, record = self.run_trial("claude-iii")
        self.assertEqual((record["void"], self.code), ("preflight", 1))
        self.assertIn("III_URL", record["errors"][0])
        self.assertNotIn("harness::send", self.iii.names())

    def test_an_iii_shell_with_other_keys_than_the_vendors_is_refused(self):
        real = self.iii.answer

        def answer(name, payload):
            said = real(name, payload)
            return {"stdout": said["stdout"] + "EXTRA=1\n"} if name == "shell::exec" else said

        self.iii.answer = answer
        folder, record = self.run_trial("claude-iii")
        self.assertEqual((record["void"], record["t0"]), ("preflight", None))
        self.assertIn("['EXTRA']", record["errors"][0])
        keys = json.loads((folder / "parity.json").read_text())["env_keys"]
        self.assertEqual(set(keys["iii"]) - set(keys["vendor"]), {"EXTRA"})
        self.assertNotIn("harness::send", self.iii.names())

    # The sign-in turn

    def test_signin_sends_the_fixed_message_and_records_the_proofs(self):
        folder, record = self.run_trial("claude-cli", "--signin", script=finished(1), limit=60)
        self.assertEqual(folder.name, "claude-cli-signin")
        self.assertEqual([p["message"] for p in self.iii.payloads("harness::send")], ["Reply with the word OK."])
        turn = json.loads((folder / "signin-turn.json").read_text())
        self.assertEqual(turn, {"arm": "claude-cli", "status": "completed", "model": "claude-opus-5-6",
                                "trust_card": False, "unwalled": [], "leftovers": []})
        self.assertFalse((folder / "grade").exists())
        self.assertLessEqual(self.minutes(record), 5)
        with self.assertRaises(FileExistsError):
            self.run_trial("claude-cli", "--signin")
        self.assertEqual(self.iii.names().count("harness::send"), 1)
        _, record = self.run_trial("claude-iii", "--signin", script=lambda minute: {}, limit=60)
        self.assertEqual((record["end"], self.minutes(record)), ("limit", 5.0))
        folder, _ = self.run_trial(
            "claude-cli", "--signin", execution="y", script=lambda minute: {"cards": ["cc_trust_1"]})
        self.assertTrue(json.loads((folder / "signin-turn.json").read_text())["trust_card"])

    def test_a_claude_cli_execution_whose_socket_path_is_too_long_is_refused(self):
        self.signed_in("y" * 8)
        with mock.patch.object(RUN, "SOCKET_BYTES", 60), self.assertRaisesRegex(RuntimeError, "too long"):
            self.run_trial("claude-cli", execution="y" * 8)
        self.assertFalse((self.root / ("y" * 8) / "claude-cli-b1").exists())
        self.assertEqual(self.run_trial("claude-cli", execution="y" * 8)[1]["end"], "quiet")
        # The daemon's own path is the longer one, up to a bound of its last name.
        daemon = f"{self.root}/{'y' * 8}/claude-cli-b2/tmp/cc-daemon-{os.getuid()}/01234567/{'n' * RUN.DAEMON_SOCKET}"
        with mock.patch.object(RUN, "SOCKET_BYTES", len(daemon) - 1), \
                self.assertRaisesRegex(RuntimeError, "is 1 bytes too long for .*/tmp/cc-daemon-"):
            self.run_trial("claude-cli", execution="y" * 8, block=2)
        self.assertFalse((self.root / ("y" * 8) / "claude-cli-b2").exists())
        with mock.patch.object(RUN, "SOCKET_BYTES", len(daemon)):
            self.assertEqual(self.run_trial("claude-cli", execution="y" * 8, block=2)[1]["end"], "quiet")

    def test_a_claude_cli_trial_is_refused_without_a_passed_signin_turn(self):
        with self.assertRaisesRegex(RuntimeError, "sign-in turn"):
            self.run_trial("claude-cli")
        for change in ({"trust_card": True}, {"unwalled": [7]}, {"status": "failed"}):
            self.signed_in(**change)
            with self.assertRaisesRegex(RuntimeError, "sign-in turn"):
                self.run_trial("claude-cli")
        self.assertFalse((self.root / "x/claude-cli-b1").exists())
        self.signed_in()
        self.assertEqual(self.run_trial("claude-cli")[1]["end"], "quiet")

    def test_the_moved_codex_login_is_given_back_at_the_cut(self):
        login = (self.cred / "codex-home/auth.json").read_text()
        self.moved_login()
        seen = []
        self.iii.on["harness::send"] = lambda: seen.append((self.cred / "codex-home/auth.json").exists())
        for arm, stays in (("codex-cli", False), ("codex-iii", True)):
            self.run_trial(arm)
            self.assertEqual(seen.pop(), stays)
            self.assertEqual((self.cred / "codex-home/auth.json").read_text(), login)

    # The block

    def test_a_round_alternates_the_families(self):
        started = self.fake_runs()
        self.assertEqual(self.block(), 0)
        arms = [args.arm for args in started]
        self.assertEqual(sorted(arms), sorted(FOUR))
        self.assertEqual([arm.split("-")[0] for arm in arms], ["claude", "codex"] * 2)
        self.assertEqual({args.model for args in started if args.arm.startswith("codex")}, {MODEL["codex"]})
        self.assertEqual([arm.split("-")[1] for arm in arms[::2]], [arm.split("-")[1] for arm in arms[1::2]])

    def test_arm_order_rotates_across_blocks(self):
        started = self.fake_runs()
        for block in (1, 2):
            self.block("--family", "claude", block=block)
        rounds = [[args.arm for args in started[n:n + 2]] for n in (0, 2)]
        for place in range(2):
            self.assertEqual({arms[place] for arms in rounds}, set(FOUR[:2]))
        self.assertEqual(rounds[1], rounds[0][1:] + rounds[0][:1])
        self.assertEqual(len({tuple(BLOCK.arm_order(FOUR[:2], seed, 1)) for seed in range(40)}), 2)

    def test_arms_limits_a_block_to_the_named_arms(self):
        started = self.fake_runs()
        for block in (1, 2):
            self.block("--arms", "claude-iii,claude-cli", block=block)
        arms = [args.arm for args in started]
        self.assertEqual(set(arms[:2]), {"claude-iii", "claude-cli"})
        self.assertEqual(arms[2:], arms[1::-1])
        whole = [arm for arm in BLOCK.arm_order(FOUR, 7, 2) if arm.startswith("claude")]  # the seeded order itself
        self.assertEqual(arms[2:], whole)
        for wrong in (("--arms", "claude-other"), ("--model", "claude=no-such-model")):
            with self.assertRaises(SystemExit):
                self.block(*wrong, block=3)
        self.assertEqual(len(started), 4)

    def test_block_stops_at_max_trials(self):
        started = self.fake_runs()
        self.assertEqual(self.block(trials=3), 1)
        self.assertEqual(len(started), 3)
        self.assertEqual(BLOCK.grade_trial.call_count, 3)  # what ran is graded
        self.assertEqual(self.block(trials=3, block=2), 1)  # across invocations
        self.assertEqual(len(started), 3)
        with self.assertRaisesRegex(RuntimeError, "cap"):
            self.block(trials=5, block=3)
        self.assertEqual(len(started), 3)

    def test_a_trial_that_cannot_be_graded_does_not_stop_the_others(self):
        started = self.fake_runs()
        BLOCK.grade_trial.side_effect = yaml.YAMLError("a broken stack file")
        self.assertEqual(self.block(), 1)
        self.assertEqual((len(started), BLOCK.grade_trial.call_count), (4, 4))

    def test_a_trial_that_never_started_is_not_counted(self):
        self.fake_grade({"work": {"amber": 0}})
        self.iii.script = finished(1)

        def counted():
            return [row["arm"] for row in json.loads((self.root / "x/cap.json").read_text())["trials"]]

        self.assertEqual(self.block("--arms", "claude-cli"), 1)  # no sign-in turn
        self.assertEqual(counted(), [])
        self.assertEqual(self.block("--arms", "claude-iii"), 0)
        self.assertEqual(self.block("--arms", "claude-iii"), 1)  # its folder exists
        self.assertEqual(counted(), ["claude-iii"])
        with mock.patch.object(RUN, "watch", side_effect=KeyError("after the send")):
            self.assertEqual(self.block("--arms", "claude-iii", block=2), 1)
        self.assertEqual(counted(), ["claude-iii"] * 2)

    def test_block_refuses_a_trial_over_the_trial_hour_cap(self):
        started = self.fake_runs()
        self.assertEqual(self.block(level="L3", hours=9), 0)
        self.assertEqual(self.block(level="L3", block=2, hours=9), 1)
        self.assertEqual(len(started), 6)  # 6 x 90 minutes are 9 hours
        cap = json.loads((self.root / "x/cap.json").read_text())
        self.assertEqual([row["limit_min"] for row in cap["trials"]], [90] * 6)

    def test_a_block_holds_one_level(self):
        started = self.fake_runs()
        self.block("--family", "claude", level="L2")
        self.assertEqual({(args.level, args.limit_min) for args in started}, {("L2", 45)})
        with self.assertRaisesRegex(RuntimeError, "level"):
            self.block("--family", "codex", level="L1")
        self.assertEqual(len(started), 2)
        self.block("--family", "codex", level="L1", block=2)
        self.assertEqual({args.level for args in started[2:]}, {"L1"})

    def test_a_level_that_needs_the_missing_score_starts_no_trial(self):
        with mock.patch.dict(sys.modules, lk_score=None):
            with self.assertRaisesRegex(SystemExit, "lk_score"):
                self.block(level="L3")
        self.assertEqual(self.iii.calls, [])
        self.assertFalse((self.root / "x").exists())

    def test_built_is_the_mean_of_the_levels_areas(self):
        self.fake_grade({"work": {"birch": 0.5, "ember": 0.4}, "run/1": {"birch": 1.0, "ember": 0.5}})
        score = mock.Mock()
        score.score.return_value = {"live": {}, "language": {}, "split_score": None}
        self.iii.script = finished(1)

        def branch():
            self.git("branch", "run/1")

        self.iii.on["harness::send"] = branch
        with mock.patch.dict(sys.modules, lk_score=score):
            self.assertEqual(self.block("--arms", "claude-iii", level="L3"), 0)
        folder = self.root / "x/claude-iii-b1"
        summary = json.loads((folder / "grade/summary.json").read_text())
        self.assertEqual(summary, {"built": 0.75, "delivered": 0.45, "built_ref": "run/1"})
        self.assertEqual({p.parent.name for p in (folder / "grade").glob("*/score.json")}, {"work", "branch"})
        self.assertIn("D", json.loads((folder / "break.json").read_text())["all"])

    def test_grader_input_is_the_snapshot_never_the_live_folder(self):
        calls = self.fake_grade({"work": {"cobalt_one": 1.0, "cobalt_two": 0.0}})
        self.iii.script = finished(1)
        self.iii.on["harness::stop"] = lambda: self.in_work("late.txt", "late")
        self.assertEqual(self.block("--arms", "claude-iii", level="C1"), 0)
        folder = self.root / "x/claude-iii-b1"
        self.assertEqual(calls, [(f"{self.private}/reference.tar", "work", "C1"), (f"{folder}/snapshot", "work", "C1")])
        self.assertTrue((folder / "work/late.txt").exists())
        BLOCK.lk_grade.extract(calls[1][0], "work", f"{self.tmp}/graded")
        self.assertFalse(Path(self.tmp, "graded/late.txt").exists())
        self.assertTrue(Path(self.tmp, "graded/TASK.md").exists())
        self.assertLess(self.iii.names().index("kill"), len(self.iii.calls))
        # The reference is graded once per execution.
        self.block("--arms", "claude-iii", level="C1", block=2)
        self.assertEqual([call[0] for call in calls].count(f"{self.private}/reference.tar"), 1)


if __name__ == "__main__":
    unittest.main()
