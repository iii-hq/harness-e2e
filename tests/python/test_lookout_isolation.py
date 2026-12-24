import importlib.util
import os
import signal
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("lk_stack", ROOT / "scripts/lookout/lk_stack.py")
STACK = importlib.util.module_from_spec(spec)
spec.loader.exec_module(STACK)
SETPRIV = ["/usr/bin/setpriv", "--reuid", "4242", "--regid", "4242", "--clear-groups"]


class LookoutIsolation(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = os.path.realpath(tmp.name)
        self.trial, self.bin, self.proc = (f"{self.tmp}/{name}" for name in ("out/run", "release", "proc"))
        for folder in (self.bin, self.proc):
            os.makedirs(folder)
        self.fake("iii")
        self.patch(mock.patch.dict(os.environ, LOOKOUT_ISOLATION="user:4242", PATH=f"{self.bin}:/usr/bin:/bin"))
        for name in ("LOOKOUT_DELIVERY_PATH", "RUSTUP_HOME", "CARGO_HOME"):
            os.environ.pop(name, None)  # patch.dict puts them back
        self.patch(mock.patch.object(STACK, "PROC", self.proc))

    def patch(self, patch):
        self.addCleanup(patch.stop)
        return patch.start()

    def fake(self, name):
        Path(self.bin, name).write_text("#!/bin/sh\nexit 0\n")
        os.chmod(f"{self.bin}/{name}", 0o755)

    def process(self, pid, *uids):
        os.makedirs(f"{self.proc}/{pid}")
        Path(self.proc, str(pid), "status").write_text(
            "Name:\tapp\nState:\tS (sleeping)\nUid:\t" + "\t".join(map(str, uids)) + "\nGid:\t4242\t4242\t4242\t4242\n")

    def test_the_variable_names_a_user_or_is_refused(self):
        self.assertEqual(STACK.isolation(), 4242)
        for value in ("", "user", "user:", "user:0", "user:00", "user:-1", "user:ubuntu", "user:1000 ", "uid:1000",
                      "user:1000\n", "user:\u0661"):
            with self.subTest(value), mock.patch.dict(os.environ, LOOKOUT_ISOLATION=value), \
                    self.assertRaisesRegex(ValueError, "LOOKOUT_ISOLATION"):
                STACK.isolation()
        del os.environ["LOOKOUT_ISOLATION"]
        self.assertIsNone(STACK.isolation())

    def test_the_wall_is_the_other_user_and_leaves_no_profile(self):
        os.makedirs(self.trial)
        self.assertEqual(STACK.wall(self.trial, [5000]), SETPRIV)
        self.assertEqual(os.listdir(self.trial), [])
        del os.environ["LOOKOUT_ISOLATION"]
        with mock.patch.object(STACK, "listeners", lambda: []):
            self.assertEqual(STACK.wall(self.trial)[1:], ["-f", f"{self.trial}/wall.sb"])
        self.assertTrue(os.path.isfile(f"{self.trial}/wall.sb"))

    def test_a_delivery_gets_the_environment_of_the_image(self):
        env = STACK.env_map(self.trial)
        self.assertEqual(env["PATH"], f"{self.trial}/bin:{self.bin}:{self.bin}:/usr/bin:/bin")
        self.assertEqual(env["PIP_BREAK_SYSTEM_PACKAGES"], "1")
        self.assertEqual(env["HOME"], f"{self.trial}/home")
        for name in ("GOTOOLCHAIN", "RUSTUP_TOOLCHAIN", "SDKROOT", "RUSTUP_HOME", "CARGO_HOME", "LOOKOUT_ISOLATION"):
            self.assertNotIn(name, env)
        os.environ.update(RUSTUP_HOME="/image/rustup", CARGO_HOME="/image/cargo",
                          LOOKOUT_DELIVERY_PATH="/image/cargo/bin:/usr/bin")
        env = STACK.env_map(self.trial)
        self.assertEqual((env["RUSTUP_HOME"], env["CARGO_HOME"]), ("/image/rustup", "/image/cargo"))
        # The grader's own PATH then holds only folders of root, and the delivery still finds the image's tools.
        self.assertEqual(env["PATH"], f"{self.trial}/bin:{self.bin}:/image/cargo/bin:/usr/bin")
        os.remove(f"{self.bin}/iii")
        with self.assertRaisesRegex(RuntimeError, "iii is not on"):
            STACK.env_map(self.trial)

    def test_no_toolchain_is_copied(self):
        with mock.patch.object(STACK.subprocess, "run") as run:
            STACK.make_trial(self.trial)
        run.assert_not_called()
        self.assertEqual({"work", "home", "tmp", "cache", "bin"}, set(os.listdir(self.trial)))

    def test_the_run_folder_is_handed_over_between_the_compose_file_and_the_start(self):
        os.makedirs(self.trial)
        outside = Path(self.tmp, "outside")
        outside.write_text("root's")
        os.symlink(outside, f"{self.trial}/link")
        compose, steps = Path(self.trial, "worker-compose.yaml"), []
        compose.write_text("engine: {url: ws://127.0.0.1:47100}\n")

        def run(command, **options):
            self.assertTrue(options["check"])
            steps.append((command, sorted(os.listdir(self.trial))))

        def popen(command, **_):
            steps.append((command, None))
            return mock.Mock(pid=77)

        with mock.patch.object(STACK.subprocess, "run", run), mock.patch.object(STACK.subprocess, "Popen", popen), \
                mock.patch.object(STACK, "_answers", side_effect=[False, True]), \
                mock.patch.dict(STACK._started, clear=True):
            STACK.up(str(compose), {}, self.trial)
        # -h and -P: the link is changed itself, never what it names. The log is the delivery's to reopen.
        self.assertEqual(steps, [
            (["chown", "-R", "-h", "-P", "4242:4242", self.trial], ["compose.log", "link", "worker-compose.yaml"]),
            ([*SETPRIV, "iii", "compose", "--up", "-f", str(compose)], None)])
        self.assertEqual(os.stat(os.path.dirname(self.trial)).st_mode & 0o777, 0o711)

    def test_leftovers_are_every_process_of_the_user(self):
        self.process(1, 0, 0, 0, 0)
        self.process(20, 4242, 4242, 4242, 4242)
        self.process(3, 4242, 4242, 4242, 4242)
        self.process(21, 0, 0, 4242, 0)  # could take the user's id back
        self.process(22, 42421, 42421, 42421, 42421)
        os.makedirs(f"{self.proc}/23")  # ended between the listing and the reading
        os.makedirs(f"{self.proc}/sys")
        self.assertEqual(STACK.leftovers(self.trial, 0), [3, 20, 21])
        with mock.patch.object(STACK, "PROC", f"{self.tmp}/none"), self.assertRaises(FileNotFoundError):
            STACK.leftovers(self.trial, 0)

    def stop(self, *rounds):
        """Runs stop_all; each round is what the killer ended with and the pids still there after it."""
        rounds, seen = iter(rounds), {}

        def run(command, **options):
            self.assertEqual(command, [*SETPRIV, "/bin/sh", "-c", "kill -KILL -1; exit 0"])
            self.assertEqual((options["env"], options["cwd"]), ({}, "/"))
            code, seen["left"] = next(rounds)
            if code is None:
                raise subprocess.TimeoutExpired(command, options["timeout"])
            if code == "no process":
                raise BlockingIOError("fork")
            return subprocess.CompletedProcess(command, code)

        with mock.patch.object(STACK.subprocess, "run", side_effect=run) as fake, \
                mock.patch.object(STACK, "leftovers", lambda *_: seen["left"]), \
                mock.patch.object(STACK.os, "kill") as kill, \
                mock.patch.object(STACK.time, "sleep"):
            try:
                STACK.stop_all()
            finally:
                self.rounds, self.killed = fake.call_count, [call.args for call in kill.call_args_list]

    def test_the_stop_goes_on_until_no_process_is_left(self):
        self.stop((0, [30, 31]), (0, []))
        self.assertEqual(self.rounds, 2)
        # Root kills what the listing shows: the user's own killer can be stopped by the delivery.
        self.assertEqual(self.killed, [(30, signal.SIGKILL), (31, signal.SIGKILL)])
        self.stop(("no process", [30]), (0, []))  # the user was at its process limit
        self.assertEqual((self.rounds, self.killed), (2, [(30, signal.SIGKILL)]))
        # The delivery may kill or freeze the killer, which runs as its own user: an empty list then proves nothing.
        self.stop((-9, []), (None, []), (0, []))
        self.assertEqual(self.rounds, 3)

    def test_a_stop_that_never_empties_raises(self):
        with self.assertRaisesRegex(RuntimeError, r"user 4242 .*pids left: 30"):
            self.stop(*[(0, [30])] * STACK.STOP_ROUNDS)
        self.assertEqual(self.rounds, STACK.STOP_ROUNDS)
        del os.environ["LOOKOUT_ISOLATION"]
        with mock.patch.object(STACK.subprocess, "run") as run, self.assertRaises(RuntimeError):
            STACK.stop_all()
        run.assert_not_called()

    def test_down_leaves_nothing_of_the_user(self):
        with mock.patch.object(STACK, "stop_all") as stop, mock.patch.object(STACK, "_iii") as iii:
            STACK.down(47100, 77)
            with self.assertRaises(ValueError):
                STACK.down(49134, 77)
        stop.assert_called_once_with()
        iii.assert_not_called()

    def read(self, path, cap=10):
        """read_delivery with the calls that need root recorded in self.ids."""
        self.ids = []
        real_open = os.open

        def opened(*args):
            self.ids.append("open")
            return real_open(*args)

        with mock.patch.multiple(
                STACK.os, open=opened, getgroups=lambda: [0, 5], getegid=lambda: 0, geteuid=lambda: 0,
                **{name: lambda value, name=name: self.ids.append((name, value))
                   for name in ("setgroups", "setegid", "seteuid")}):
            return STACK.read_delivery(path, cap)

    def test_a_file_of_the_delivery_is_read_as_its_user(self):
        file, link, fifo = (Path(self.tmp, name) for name in ("file", "link", "fifo"))
        file.write_bytes(b"0123456789")
        os.symlink(file, link)
        os.mkfifo(fifo)
        ids = [("setgroups", []), ("setegid", 4242), ("seteuid", 4242), "open",
               ("seteuid", 0), ("setegid", 0), ("setgroups", [0, 5])]
        self.assertEqual(self.read(file), b"0123456789")
        self.assertEqual(self.ids, ids)
        for path, cap in ((file, 9), (link, 10), (fifo, 10), (self.tmp, 10), (f"{self.tmp}/none", 10)):
            with self.subTest(path), self.assertRaises(OSError):
                self.read(path, cap)
            self.assertEqual(self.ids, ids)
        del os.environ["LOOKOUT_ISOLATION"]
        self.assertEqual(self.read(link, 1), b"0123456789")
        self.assertEqual([step for step in self.ids if step != "open"], [])


if __name__ == "__main__":
    unittest.main()
