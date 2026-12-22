import importlib.util
import json
import os
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/lookout/{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


STACK = load("lk_stack")
KEYS = {"PATH", "HOME", "TMPDIR", "CLAUDE_CODE_TMPDIR", "LANG", "RUSTUP_HOME", "CARGO_HOME", "RUSTUP_TOOLCHAIN",
        "GOTOOLCHAIN", "GOPATH", "GOMODCACHE", "GOCACHE", "npm_config_cache", "UV_CACHE_DIR", "PIP_CACHE_DIR",
        "GIT_CONFIG_NOSYSTEM", "III_TELEMETRY_ENABLED"}
# Records what it was given, then answers one connection on the engine's port and exits.
FAKE_SANDBOX = """import json, os, socket, sys
with open({record!r}, "w") as f:
    json.dump({{"argv": sys.argv[1:], "cwd": os.getcwd(), "env": dict(os.environ)}}, f)
s = socket.create_server(("127.0.0.1", {port}))
s.accept()
"""


class LookoutStack(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = os.path.realpath(tmp.name)
        self.trial, self.tool, self.bin = (os.path.join(self.tmp, n) for n in ("trial", "toolchain", "bin"))
        for folder in (self.trial, self.tool, self.bin):
            os.makedirs(folder)
        for patch in (mock.patch.object(STACK, "T", self.tool),
                      mock.patch.dict(os.environ, PATH=f"{self.bin}:/usr/bin:/bin", III_URL="ws://127.0.0.1:1")):
            patch.start()
            self.addCleanup(patch.stop)

    def fake(self, name, body, interpreter="/bin/sh"):
        path = Path(self.bin, name)
        path.write_text(f"#!{interpreter}\n{body}")
        path.chmod(0o755)

    def fake_output(self, name, text):
        Path(self.tmp, f"{name}.out").write_text(text)
        self.fake(name, f"cat '{self.tmp}/{name}.out'\n")

    def start(self):
        port, record = STACK.free_port(), os.path.join(self.tmp, "record.json")
        self.fake("sandbox-exec", FAKE_SANDBOX.format(record=record, port=port), sys.executable)
        compose = Path(self.trial, "worker-compose.yaml")
        compose.write_text(f"engine: {{url: ws://127.0.0.1:{port}}}\n")
        env = {**STACK.env_map(self.trial), "PATH": f"{self.bin}:/usr/bin:/bin"}
        got = STACK.up(os.path.relpath(compose), env, self.trial)
        self.assertEqual(got["port"], port)
        STACK._started[got["pid"]].wait(10)
        return json.loads(Path(record).read_text()), str(compose)

    def test_env_map_has_no_iii_url(self):
        env = STACK.env_map(self.trial)
        self.assertNotIn("III_URL", env)
        self.assertEqual(set(env), KEYS)

    def test_env_map_paths_are_inside_the_trial_or_toolchain(self):
        env = STACK.env_map(self.trial)
        self.assertEqual(env.pop("PATH"),
                         f"{self.trial}/cargo/bin:{self.tool}/bin:/usr/bin:/bin:/usr/sbin:/sbin")
        paths = [v for v in env.values() if "/" in v]
        self.assertEqual(len(paths), 11)
        for path in paths:
            self.assertTrue(path.startswith(self.trial + "/"), path)

    def test_call_always_passes_engine(self):
        self.fake("iii", "exec '%s' -c 'import json, os, sys; "
                         "print(json.dumps({\"argv\": sys.argv[1:], \"url\": os.environ.get(\"III_URL\")}))' \"$@\"\n"
                  % sys.executable)
        got = STACK.call(47100, "hello::node", {"a": 1}, timeout_ms=5000)
        self.assertEqual(got["argv"], ["call", "--engine", "ws://127.0.0.1:47100", "hello::node",
                                       "--json", '{"a": 1}', "--timeout-ms", "5000"])
        self.assertIsNone(got["url"])
        self.fake("iii", "exit 0\n")  # a null answer, such as the status of a session that has no turn
        self.assertIsNone(STACK.call(47100, "harness::status", {}))
        self.fake("iii", "echo 'no such function' >&2; exit 1\n")
        with self.assertRaisesRegex(RuntimeError, "no such function"):
            STACK.call(47100, "hello::node", {})

    def test_down_never_names_another_port(self):
        self.fake("iii", f"echo \"$@\" >> '{self.tmp}/calls'\n")
        # A child nobody collected yet: a zombie still answers signal 0.
        child = subprocess.Popen(["/bin/sh", "-c", "exit 0"])
        STACK._started[child.pid] = child
        STACK.down(47100, child.pid)
        self.assertEqual(Path(self.tmp, "calls").read_text(), "kill --port 47100\n")
        with self.assertRaises(ValueError):
            STACK.down(49134, child.pid)
        self.assertEqual(Path(self.tmp, "calls").read_text(), "kill --port 47100\n")

    def test_free_port_skips_a_listening_port(self):
        with socket.socket() as s:
            try:
                s.bind(("127.0.0.1", 47100))
            except OSError:
                self.skipTest("port 47100 is taken on this machine")
            s.listen()
            self.assertEqual(STACK.free_port(), 47101)
            self.assertEqual(STACK.free_port(exclude=[47101]), 47102)

    def test_up_runs_under_the_wall(self):
        got, compose = self.start()
        self.assertEqual(got["argv"], ["-f", f"{self.trial}/wall.sb", "iii", "compose", "--up", "-f", compose])
        self.assertTrue(os.path.isfile(f"{self.trial}/wall.sb"))
        self.assertNotIn("III_URL", got["env"])

    def test_refuses_while_another_iii_runs(self):
        date = "Mon Dec 21 10:00:00 2026"
        row = f"  70     1   501 {date}     iii\n"
        self.fake_output("ps", row)
        with self.assertRaisesRegex(RuntimeError, "70"):
            STACK.refuse_if_other_iii()
        # Ours, and the engine it started, are not "other"; neither is a name that only starts with iii.
        self.fake_output("ps", f"{row}  71    70   501 {date}     iii\n  72     1   501 {date}     iii Desktop\n")
        with mock.patch.dict(STACK._started, {70: None}):
            STACK.refuse_if_other_iii()

    def test_leftovers_lists_only_trial_processes(self):
        t0 = time.mktime((2026, 12, 21, 10, 0, 0, 0, 0, -1))
        me, new, old = os.getuid(), "Mon Dec 21 10:00:05 2026", "Mon Dec 21 09:59:00 2026"
        rows = [(10, me, new, f"{self.trial}/work", "/usr/bin/tail"),      # works in the trial
                (11, me, new, "/", f"{self.tool}/bin/claude"),             # runs from the toolchain
                (12, me, new, "/", f"{self.trial}/work/target/app"),       # runs from the trial
                (13, me, new, "/", "/bin/zsh"),                            # neither
                (14, me, old, f"{self.trial}/work", "/bin/zsh"),           # started before
                (15, me, new, f"{self.trial}-2/work", "/bin/zsh"),         # a sibling with the same prefix
                (16, me + 1, new, f"{self.trial}/work", "/bin/zsh")]       # another user
        self.fake_output("ps", "".join(f"{p:5} 1 {u} {s}     x\n" for p, u, s, _, _ in rows))
        self.fake_output("lsof", "".join(
            f"p{p}\nfcwd\nn{cwd}\nftxt\nn{exe}\nftxt\nn{self.tool}/lib/mapped.dylib\n" for p, _, _, cwd, exe in rows))
        self.assertEqual(STACK.leftovers(self.trial, t0), [10, 11, 12])

    def test_wall_allows_back_by_operation(self):
        self.assertEqual(STACK.wall(self.trial), ["sandbox-exec", "-f", f"{self.trial}/wall.sb"])
        profile = Path(self.trial, "wall.sb").read_text()
        rules = [line for line in profile.splitlines() if line and not line.startswith(";")]
        self.assertEqual(rules[:2], ["(version 1)", "(allow default)"])
        back = [f'(allow file-read-data file-write* (subpath "{self.trial}"))',
                f'(allow file-read-data (subpath "{self.tool}"))']
        self.assertEqual(rules[4:6], back)
        self.assertTrue(rules[6].startswith(f'(deny file-write* (subpath "{self.trial}/evidence") '))
        for name in ("snapshot", "grade", "parity.json", "break.json", "signin-turn.json", "wall.sb"):
            self.assertIn(f'"{self.trial}/{name}")', rules[6])
        self.assertTrue(rules[2].startswith('(deny file-read-data (subpath "/Volumes") '))
        self.assertTrue(rules[3].startswith('(deny file-write* (subpath "/Volumes") '))
        self.assertEqual(rules[-2:], ["(deny signal)", "(allow signal (target same-sandbox))"])
        self.assertNotIn("allow file-read*", profile)
        self.assertNotIn("@", profile)

    def test_every_trial_commits_under_one_invented_name(self):
        self.fake("cp", "exit 0\n")  # the toolchain's clones
        trial = f"{self.tmp}/fresh"
        STACK.make_trial(trial)
        self.assertEqual(Path(trial, "home/.gitconfig").read_text(),
                         "[user]\n\tname = lookout\n\temail = lookout@example.invalid\n")

    def test_up_starts_inside_the_trial_folder(self):
        got, _ = self.start()
        self.assertEqual(got["cwd"], self.trial)


if __name__ == "__main__":
    unittest.main()
