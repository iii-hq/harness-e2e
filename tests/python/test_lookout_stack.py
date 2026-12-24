import contextlib
import importlib.util
import io
import json
import os
import re
import shutil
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
KEYS = {"PATH", "SDKROOT", "CLANG_MODULE_CACHE_PATH", "HOME", "TMPDIR", "CLAUDE_CODE_TMPDIR", "TMPPREFIX", "LANG",
        "RUSTUP_HOME", "CARGO_HOME", "RUSTUP_TOOLCHAIN",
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
        self.fake("lsof", "exit 1\n")  # nothing listens

    def fake(self, name, body, interpreter="/bin/sh"):
        path = Path(self.bin, name)
        path.write_text(f"#!{interpreter}\n{body}")
        path.chmod(0o755)

    def fake_output(self, name, text):
        Path(self.tmp, f"{name}.out").write_text(text)
        self.fake(name, f"cat '{self.tmp}/{name}.out'\n")

    def listen(self, *names):
        self.fake_output("lsof", "COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME\n" + "".join(
            f"iii 70 me 9u IPv4 0x1 0t0 TCP {name} (LISTEN)\n" for name in names))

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
        # Apple's own tools come before the shims of /usr/bin, which keep a cache outside the trial.
        self.assertEqual(env.pop("PATH"), ":".join((f"{self.trial}/bin", f"{self.trial}/cargo/bin", f"{self.tool}/bin",
                                                    *STACK.APPLE_BIN, "/usr/bin", "/bin", "/usr/sbin", "/sbin")))
        self.assertEqual(env.pop("SDKROOT"), STACK.SDK)
        if shutil.which("xcrun"):  # a Mac
            self.assertEqual((len(STACK.APPLE_BIN), os.path.isdir(STACK.SDK)), (2, True))
        paths = [v for v in env.values() if "/" in v]
        self.assertEqual(len(paths), 13)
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

    def test_a_probe_holds_no_port_after_it(self):
        left = []

        class Recorded(socket.socket):
            def connect_ex(self, address):
                code = super().connect_ex(address)
                left.append(self.getsockname()[1])
                return code

        with socket.create_server(("127.0.0.1", 0)) as server:
            with mock.patch.object(STACK.socket, "socket", Recorded):
                self.assertTrue(STACK._answers(server.getsockname()[1]))
            server.settimeout(1)
            with contextlib.suppress(OSError):  # the engine closes its side after the probe closed
                server.accept()[0].close()
            with socket.socket() as s:  # as `free_port` asks: Linux refused this for a minute after a usual close
                s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                s.bind(("127.0.0.1", left[0]))

    def test_a_connection_that_reached_itself_is_no_listener(self):
        class Itself(socket.socket):
            def connect_ex(self, address):
                self.bind(address)  # it leaves from the port it goes to, as Linux may choose by itself
                return super().connect_ex(address)

        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        with mock.patch.object(STACK.socket, "socket", Itself):
            self.assertFalse(STACK._answers(port))

    def test_up_runs_under_the_wall(self):
        got, compose = self.start()
        self.assertEqual(got["argv"], ["-f", f"{self.trial}/wall.sb", "iii", "compose", "--up", "-f", compose])
        self.assertTrue(os.path.isfile(f"{self.trial}/wall.sb"))
        self.assertNotIn("III_URL", got["env"])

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
        self.fake_output("ps", "".join(f"{p:5} {u} {s}\n" for p, u, s, _, _ in rows))
        self.fake_output("lsof", "".join(
            f"p{p}\nfcwd\nn{cwd}\nftxt\nn{exe}\nftxt\nn{self.tool}/lib/mapped.dylib\n" for p, _, _, cwd, exe in rows))
        self.assertEqual(STACK.leftovers(self.trial, t0), [10, 11, 12])
        self.assertEqual(STACK.leftovers(self.trial, t0, shared=False), [10, 12])

    def test_the_wall_is_not_looked_up_in_the_trial(self):
        self.fake("sandbox-exec", "exit 0\n")
        os.makedirs(f"{self.trial}/bin")
        planted = Path(self.trial, "bin/sandbox-exec")
        planted.write_text("#!/bin/sh\nexit 0\n")
        planted.chmod(0o755)
        # subprocess looks a bare name up in the PATH it is given, and a trial's PATH starts in the trial.
        self.assertEqual(STACK.env_map(self.trial)["PATH"].split(":")[0], f"{self.trial}/bin")
        self.assertEqual(STACK.wall(self.trial)[0], f"{self.bin}/sandbox-exec")

    def test_wall_allows_back_by_operation(self):
        self.fake("sandbox-exec", "exit 0\n")
        self.assertEqual(STACK.wall(self.trial), [f"{self.bin}/sandbox-exec", "-f", f"{self.trial}/wall.sb"])
        profile = Path(self.trial, "wall.sb").read_text()
        rules = [line for line in profile.splitlines() if line and not line.startswith(";")]
        self.assertEqual(rules[:2], ["(version 1)", "(allow default)"])
        back = [f'(allow file-read-data file-write* (subpath "{self.trial}"))',
                f'(allow file-read-data (subpath "{self.tool}"))']
        self.assertEqual(rules[5:7], back)
        self.assertTrue(rules[7].startswith(f'(deny file-write* (subpath "{self.trial}/evidence") '))
        for name in ("snapshot", "grade", "parity.json", "break.json", "signin-turn.json", "wall.sb"):
            self.assertIn(f'"{self.trial}/{name}")', rules[7])
        self.assertTrue(rules[2].startswith('(deny file-read-data (subpath "/Volumes") '))
        # Where one trial could leave a file for the next.
        for shared in ("/private/tmp", "/private/var/tmp", "/private/var/folders", "/Users/Shared"):
            self.assertIn(f'(subpath "{shared}")', rules[2])
        # Every write is refused before the trial and the devices are allowed back.
        self.assertEqual(rules[3:5], ["(deny file-write*)", '(allow file-write* (subpath "/dev"))'])
        self.assertEqual(rules[-2:], ["(deny signal)", "(allow signal (target same-sandbox))"])
        # Neither a file nor a socket: typing into a terminal, LaunchServices, Apple events, the clipboard.
        self.assertEqual(rules[-6:-2], ["(deny file-ioctl (ioctl-command #x80017472))", "(deny lsopen)",
                                        "(deny appleevent-send)",
                                        '(deny mach-lookup (global-name "com.apple.pasteboard.1"))'])
        self.assertNotIn("allow file-read*", profile)
        self.assertNotIn("@", profile)

    def test_listeners_are_the_ports_lsof_lists(self):
        self.assertEqual(STACK.listeners(), [])
        self.listen("127.0.0.1:49134", "[::1]:8080", "*:5000", "[::1]:49134", "192.168.0.2:22")
        self.assertEqual(STACK.listeners(), [22, 5000, 8080, 49134])

    def test_no_profile_is_written_when_lsof_does_not_list_the_ports(self):
        head = "echo COMMAND PID NAME; "
        for body in ("echo broken >&2; exit 1", "exit 2", "exit 0", head + "echo 'x 1 TCP *:80 (LISTEN)'; exit 1",
                     head + "echo 'x 1 TCP *:http (LISTEN)'", head,
                     head + "echo 'x 1 TCP *:80 (LISTEN)'; echo 'x 1 TCP *:http (LISTEN)'"):
            self.fake("lsof", body + "\n")
            with self.assertRaisesRegex(RuntimeError, "lsof did not list"):
                STACK.wall(self.trial)
        os.remove(f"{self.bin}/lsof")
        with mock.patch.dict(os.environ, PATH=self.bin), self.assertRaises(FileNotFoundError):
            STACK.wall(self.trial)
        self.assertFalse(os.path.exists(f"{self.trial}/wall.sb"))

    def test_the_first_wall_fences_the_ports_and_later_ones_keep_it(self):
        self.listen("127.0.0.1:49134", "*:5000")
        command = STACK.wall(self.trial)
        rules = Path(self.trial, "wall.sb").read_text().splitlines()
        self.assertEqual(rules[-4:], ['(deny network-outbound (remote ip "localhost:5000"))',
                                      '(deny network-outbound (remote tcp6 "*:5000"))',
                                      '(deny network-outbound (remote ip "localhost:49134"))',
                                      '(deny network-outbound (remote tcp6 "*:49134"))'])
        # The last rule that matches wins.
        self.assertEqual([rule for rule in rules if "unix-socket" in rule], [
            "(deny network-outbound (remote unix-socket))",
            f'(allow network-outbound (remote unix-socket (subpath "{self.trial}")))',
            '(allow network-outbound (remote unix-socket (path-literal "/private/var/run/mDNSResponder")))'])
        self.fake("lsof", f"touch '{self.tmp}/asked'; exit 1\n")
        self.assertEqual(STACK.wall(self.trial), command)
        self.assertFalse(os.path.exists(f"{self.tmp}/asked"))
        self.assertEqual(Path(self.trial, "wall.sb").read_text().splitlines(), rules)
        self.assertEqual(STACK.fence(self.trial), [5000, 49134])
        # The probe reads the same ports: with none it would test none and still pass.
        sed = re.search(r"\$\((sed .*)\); do", (ROOT / "scripts/lookout/wall_probe.sh").read_text())[1]
        self.assertEqual(subprocess.run(["/bin/bash", "-c", sed], env={**os.environ, "trial": self.trial}, check=True,
                                        stdout=subprocess.PIPE, text=True).stdout, "5000\n49134\n")

    def test_the_probe_gets_a_socket_beside_the_trial_that_is_removed_after(self):
        os.symlink(self.bin, f"{self.tool}/bin")  # the probe runs with the trial's PATH
        beside = f"{self.tmp}/.wall-{os.getpid()}"
        connect = "import socket, sys; socket.socket(socket.AF_UNIX).connect(sys.argv[1])"
        for last, ok in (("echo WALL OK", True), ("exit 1", False)):
            # sandbox-exec -f <profile> bash -c <text> <name> <trial> <T> <home> <private> <pid> <socket>
            self.fake("sandbox-exec", f"'{sys.executable}' -c '{connect}' \"${{12}}\" || exit 9\n"
                                      f"echo \"${{12}}\"\n{last}\n")
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(STACK.probe(self.trial), ok)
            self.assertIn(beside, out.getvalue().splitlines())
            self.assertFalse(os.path.lexists(beside))
        self.fake("lsof", "exit 2\n")
        os.remove(f"{self.trial}/wall.sb")
        with contextlib.redirect_stdout(io.StringIO()), self.assertRaises(RuntimeError):
            STACK.probe(self.trial)
        self.assertFalse(os.path.lexists(beside))
        Path(beside).write_text("mine")  # only a socket it made itself is removed
        with contextlib.redirect_stdout(io.StringIO()), self.assertRaises(OSError):
            STACK.probe(self.trial)
        self.assertEqual(Path(beside).read_text(), "mine")

    def test_every_trial_commits_under_one_invented_name(self):
        self.fake("cp", "exit 0\n")  # the toolchain's clones
        trial = f"{self.tmp}/fresh"
        STACK.make_trial(trial)
        self.assertEqual(Path(trial, "home/.gitconfig").read_text(),
                         "[user]\n\tname = lookout\n\temail = lookout@example.invalid\n")

    def test_a_trial_keeps_its_temporary_files_and_its_path_where_the_system_would_not(self):
        self.fake("cp", "exit 0\n")
        trial = f"{self.tmp}/fresh"
        STACK.make_trial(trial)
        env = STACK.env_map(trial)
        # macOS mktemp ignores TMPDIR when it is given no place.
        for args in (["-d"], ["-t", "pre.XXXXXX"], ["-dt", "pre.XXXXXX"]):
            made = subprocess.run(["mktemp", *args], env=env, capture_output=True, text=True, check=True).stdout
            self.assertEqual(os.path.dirname(made.strip()), f"{trial}/tmp")
        made = subprocess.run(["mktemp", "named.XXXXXX"], env=env, cwd=trial, capture_output=True, text=True)
        self.assertRegex(made.stdout, r"^named\.\w{6}\n$")  # a place that was given is kept
        for name in (".zprofile", ".profile"):  # a login shell puts the system's folders first
            self.assertEqual(Path(trial, "home", name).read_text(), f'export PATH="{env["PATH"]}:$PATH"\n')

    def test_a_new_trial_folder_has_its_wall_before_anything_else_enters_it(self):
        self.fake("cp", "exit 0\n")
        self.fake_output("lsof", "COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME\nx 1 u 3u IPv4 0 0t0 TCP *:5000 (LISTEN)\n")
        trial = f"{self.tmp}/fresh"
        STACK.make_trial(trial)
        self.assertEqual(STACK.fence(trial), [5000])

    def test_up_starts_inside_the_trial_folder(self):
        got, _ = self.start()
        self.assertEqual(got["cwd"], self.trial)


if __name__ == "__main__":
    unittest.main()
