import contextlib
import importlib.util
import json
import os
import shutil
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SAMPLE = ROOT / "tests/python/fixtures/lookout/rubric-sample.json"
WORK = "/runs/r1/agent"  # where the agent worked; the stack's folder is not beside it
SETPRIV = ["/usr/bin/setpriv", "--reuid", "4242", "--regid", "4242", "--clear-groups"]
spec = importlib.util.spec_from_file_location("lk_grade", ROOT / "scripts/lookout/lk_grade.py")
GRADE = importlib.util.module_from_spec(spec)
spec.loader.exec_module(GRADE)
STACK = GRADE.lk_stack
TAR = shutil.which("tar")


class LookoutGradeCi(unittest.TestCase):
    """Gradings at level C2 of the sample: two domains, three areas. Nothing starts:
    the stack is a fake with a clock of its own, and `commands` holds what would have run."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = os.path.realpath(tmp.name)
        self.private = Path(self.tmp, "private")
        self.clock, self.commands, self.called, self.starts = 0, [], [], []
        (self.private / "cases/hidden").mkdir(parents=True)
        shutil.copy(SAMPLE, self.private / "rubric.json")
        self.patch(mock.patch.dict(os.environ))
        for name in ("LOOKOUT_ISOLATION", "LOOKOUT_RUBRIC"):
            os.environ.pop(name, None)
        self.patch(mock.patch.object(GRADE.lk_private, "PRIVATE", str(self.private)))
        self.level = GRADE.lk_private.level("C2")
        self.listed = self.level["functions"]
        for area in self.level["areas"]:
            (self.private / f"cases/hidden/{area}.json").write_text(json.dumps([
                {"id": f"{area}-{n}", "lib": False, "steps": [self.step(self.listed[0])]} for n in range(4)]))
        self.patch(mock.patch.multiple(
            GRADE, CACHE=f"{self.tmp}/none", packages=dict,
            read_probes=lambda *_: {name: [{"id": name, "steps": [self.step(self.level["functions"][0])]}]
                                    for name in self.level["domains"]}))
        self.patch(mock.patch.multiple(
            STACK, make_trial=os.makedirs, env_map=lambda trial: {}, first_port=lambda: 47100, up=self.up,
            down=lambda **_: None, leftovers=lambda *_: [], _alive=lambda pid: True, _iii=self.iii))
        self.patch(mock.patch.multiple(GRADE.time, monotonic=lambda: self.clock, sleep=self.sleep))

    def patch(self, patch):
        self.addCleanup(patch.stop)
        return patch.start()

    def step(self, function):
        return {"function": function, "payload": {}, "expected": 1, "compare": "exact"}

    def sleep(self, seconds):
        self.clock += seconds

    def up(self, file, env, run):
        self.starts.append(json.loads(Path(file).read_text())["containers"])
        return {"port": 47100, "pid": 77}

    def iii(self, *args, timeout):
        """A call to a contract function takes a second; Compose never says how its containers are."""
        name, answer = args[3], {}
        self.called.append(name)
        if name == "engine::functions::list":
            answer = {"functions": [{"function_id": id, "namespace": "default", "worker_name": "api"}
                                    for id in self.listed]}
        elif name == "engine::workers::list":
            answer = {"workers": [{"name": "api", "runtime": "go"}]}
        elif name == "compose::status":
            return subprocess.CompletedProcess(args, 1, "", "busy")
        elif name.startswith("lookout::"):
            self.clock, answer = self.clock + 1, 1
        return subprocess.CompletedProcess(args, 0, json.dumps(answer), "")

    def snapshot(self, containers=None, stack=None, trial=None, links=None):
        folder = Path(tempfile.mkdtemp(dir=self.tmp))
        (folder / "work/api").mkdir(parents=True)
        (folder / "work/api/go.mod").write_text("module api\n")
        if containers:
            (folder / "work/worker-compose.yaml").write_text(json.dumps({"containers": containers}))
        for name, target in (links or {}).items():
            os.symlink(target, folder / "work" / name)
        subprocess.run([TAR, "-C", folder / "work", "-cf", folder / "work.tar", "."], check=True)
        for name, added in (("t0", {}), ("cut", stack or {})):
            (folder / f"stack-{name}.yaml").write_text(json.dumps({"containers": added}))
        (folder / "trial.json").write_text(json.dumps({"work": WORK, **(trial or {})}))
        return folder

    def grade(self, snapshot, **options):
        self.out = tempfile.mkdtemp(dir=self.tmp) + "/out"
        got = GRADE.grade(str(snapshot), "work", self.out, "C2", **options)
        self.assertEqual(json.loads(Path(self.out, "grade.json").read_text()), got)
        return got

    @contextlib.contextmanager
    def mode(self):
        """The Linux mode, with what needs root or another user recorded in place of done."""
        real, chown = subprocess.run, mock.Mock()

        def run(command, **options):
            self.commands.append((command, options))
            return real(command[len(SETPRIV):] if command[:len(SETPRIV)] == SETPRIV else command, **options)

        with mock.patch.dict(os.environ, LOOKOUT_ISOLATION="user:4242"), \
                mock.patch.object(GRADE.subprocess, "run", run), mock.patch.object(GRADE.os, "chown", chown), \
                mock.patch.object(STACK, "stop_all") as self.stop_all, \
                mock.patch.object(STACK, "read_delivery", side_effect=lambda path, cap: Path(path).read_bytes()
                                  ) as self.read:
            yield chown

    # The stack's folder and the refusals

    def test_paths_of_the_stack_file_start_at_the_stacks_own_folder(self):
        stack = {"near": {"worker": "path://../r1/agent/api"}, "full": {"worker": f"path://{WORK}/api"},
                 "off": {"worker": "path://../../agent/api"}, "out": {"worker": "path:///runs/r2/api"}}
        got = self.grade(self.snapshot(stack=stack, trial={"stack_dir": "/runs/stack-r1"}))
        self.assertEqual({key: row["path"] for key, row in got["containers"].items()}, {"near": "api", "full": "api"})
        self.assertEqual(got["refused"], 2)
        # Without the field, the folder is the one of a local trial: `stack` beside the work folder.
        got = self.grade(self.snapshot(stack={"near": {"worker": "path://../agent/api"}}))
        self.assertEqual((list(got["containers"]), got["refused"]), (["near"], 0))

    def test_only_containers_outside_the_folder_are_counted(self):
        got = self.grade(self.snapshot({
            "api": {"worker": "path://api"}, "a": {"worker": "path://../x"},
            "b": {"worker": "path://api", "working_dir": "/runs/r2", "env_file": ["../y"]},
            "c": {"worker": "package://other", "version": "1.0.0"}, "d": {"worker": "path://${NONE}"}}))
        self.assertEqual((got["refused"], len(got["breaches"])), (2, 4))

    # The Linux mode

    def test_the_archive_is_unpacked_from_standard_input_as_the_other_user(self):
        snapshot = self.snapshot({"api": {"worker": "path://api"}})
        with self.mode() as chown:
            self.grade(snapshot)
        cand = f"{self.out}/run/cand"
        (command, options), = self.commands
        self.assertEqual(command, [*SETPRIV, "tar", "--no-same-owner", "-xf", "-", "-C", cand])
        self.assertEqual((options["stdin"].name, options["cwd"], options["check"]),
                         (f"{snapshot}/work.tar", "/", True))
        chown.assert_called_once_with(cand, 4242, 4242)
        self.assertTrue(os.path.isfile(f"{cand}/api/go.mod"))
        self.stop_all.assert_called_with()
        with mock.patch.object(GRADE.subprocess, "run") as run:
            GRADE.extract(str(snapshot), "work", f"{self.tmp}/plain")
        run.assert_called_once_with(["tar", "-xf", f"{snapshot}/work.tar", "-C", f"{self.tmp}/plain"], check=True)

    def test_only_the_grader_reads_its_output(self):
        snapshot = self.snapshot({"api": {"worker": "path://api"}})
        with self.mode():
            self.grade(snapshot)
        self.assertEqual(stat.S_IMODE(os.stat(f"{self.out}/grade.json").st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(os.stat(self.out).st_mode), 0o711)
        self.grade(snapshot)
        plain = Path(self.tmp, "plain")
        plain.write_text("")
        self.assertEqual(os.stat(f"{self.out}/grade.json").st_mode, os.stat(plain).st_mode)

    def test_a_manifest_is_read_as_the_other_user(self):
        snapshot = self.snapshot({"api": {"worker": "path://api"}})
        with self.mode():
            got = self.grade(snapshot)
            self.assertEqual(got["workers"]["api"]["manifests"], {"go.mod": "module api\n"})
            self.read.assert_any_call(f"{self.out}/run/cand/api/go.mod", GRADE.TEXT_MAX)
            self.read.side_effect = PermissionError
            got = self.grade(snapshot)
        self.assertEqual((got["stage"], got["workers"]["api"]["manifests"]), ("graded", {}))

    def test_a_snapshot_that_does_not_unpack_is_the_deliverys_zero(self):
        good = {"api": {"worker": "path://api"}}
        broken, unnamed, unloaded, odd = (self.snapshot(good) for _ in range(4))
        (broken / "work.tar").write_text("not an archive" * 100)
        (unnamed / "trial.json").write_text('{"work": 3}')
        (unloaded / "stack-cut.yaml").write_text("{")
        for name, make in (("pipe", os.mkfifo), ("twin", lambda path: os.link(odd / "work/api/go.mod", path))):
            make(odd / "work" / name)
            subprocess.run([TAR, "-C", odd / "work", "-cf", odd / "work.tar", "."], check=True)
            with self.subTest(name), self.mode():
                self.assertEqual(self.grade(odd)["stage"], "copy")
            os.remove(odd / "work" / name)
        for snapshot in (broken, unnamed, unloaded):
            with self.subTest(snapshot), self.mode():
                got = self.grade(snapshot)
                self.assertEqual((got["stage"], len(got["breaches"]), set(got["areas"].values())), ("copy", 1, {0}))
            with self.assertRaises(Exception):  # a local snapshot is the grader's own work
                self.grade(snapshot)
        # With the disk full the unpack fails for any delivery: the grader's fault, never a counted zero.
        with self.mode(), mock.patch.object(GRADE.shutil, "disk_usage", return_value=mock.Mock(free=1 << 20)), \
                self.assertRaises(subprocess.CalledProcessError):
            self.grade(broken)
        self.assertEqual(self.starts, [])

    # The deadline

    def test_cases_after_the_deadline_keep_their_zero(self):
        snapshot = self.snapshot({"api": {"worker": "path://api"}})
        self.assertEqual(set(self.grade(snapshot)["cases"].values()), {1})
        # Compose never gives its status, and what registered is graded all the same.
        self.clock, self.listed = 0, self.listed[:-1]
        self.called.clear()
        got = self.grade(snapshot, deadline_s=GRADE.STATUS_S + 76, wait_s=50)
        self.assertEqual(got["registered"], dict.fromkeys(self.listed, "api"))
        self.assertEqual(got["stage"], "graded")
        values = list(got["cases"].values())
        self.assertEqual(values, sorted(values, reverse=True))
        self.assertTrue(0 < sum(values) < len(values), values)
        self.assertEqual((got["stops"], set(got["probed"].values())), ({}, {False}))
        self.assertNotIn("compose::down", self.called)

    def test_an_area_edge_that_hangs_leaves_time_for_the_stop_test(self):
        table = json.loads(SAMPLE.read_text())
        table["levels"]["C2"]["edge"] = True
        (self.private / "rubric.json").write_text(json.dumps(table))
        rows = [{"id": "e0", "lib": False, "steps": [self.step(self.listed[0])]},
                *({"id": f"e{n}", "lib": False, "class": f"k{n:03}", "control": "e0",
                   "steps": [self.step(self.listed[1])]} for n in range(1, 200))]
        (self.private / "cases/hidden/edge.json").write_text(json.dumps(rows))
        real = self.iii

        def iii(*args, timeout):
            if args[3] == self.listed[1]:
                self.called.append(args[3])
                self.clock += 30
                raise subprocess.TimeoutExpired("iii", timeout)
            return real(*args, timeout=timeout)

        with mock.patch.object(STACK, "_iii", iii):
            got = self.grade(self.snapshot({"api": {"worker": "path://api"}, "b": {"worker": "path://api"}}),
                             deadline_s=3600)
        self.assertEqual((got["edge"]["classes"], len(got["edge"]["failed"]), got["areas"]["edge"]), (199, 199, 0))
        self.assertLess(self.called.count(self.listed[1]), 199)
        self.assertEqual((set(got["stops"]), set(got["probed"].values())), ({"api", "b"}, {True}))
        self.assertNotIn(0, [value for id, value in got["cases"].items() if not id.startswith("e")])

    def test_the_wait_for_the_functions_has_its_own_limit_inside_the_deadline(self):
        self.listed = []
        snapshot = self.snapshot({"api": {"worker": "path://api"}})
        for options, limit in (({}, GRADE.WAIT_S), ({"wait_s": 600}, 600), ({"wait_s": 600, "deadline_s": 70}, 70)):
            self.clock = 0
            got = self.grade(snapshot, **options)
            self.assertEqual(got["registered"], {})
            status = 0 if "deadline_s" in options else GRADE.STATUS_S
            self.assertTrue(limit + status <= self.clock <= limit + status + 3 * GRADE.POLL_S, (options, self.clock))
        self.assertEqual(GRADE._ends, float("inf"))  # the next grading starts with none

    def test_the_second_start_is_under_the_same_deadline(self):
        snapshot = self.snapshot({"api": {"worker": "path://api"}, "b": {"worker": "path://api",
                                                                         "start_after": ["api"]}})
        got = self.grade(snapshot)
        self.assertEqual((len(self.starts), set(got["stops"])), (2, {"api", "b"}))
        spent, self.clock = self.clock, 0
        self.starts.clear()
        got = self.grade(snapshot, deadline_s=GRADE.STATUS_S + 1)
        self.assertEqual((len(self.starts), got["stops"]), (1, {}))
        # It starts, and the time ends in its wait or in its stop test: only answers obtained are kept.
        self.clock = 0
        self.starts.clear()
        got = self.grade(snapshot, deadline_s=spent - 3)
        self.assertEqual((len(self.starts), set(got["stops"])), (2, {"api"}))

    def test_a_call_to_compose_ends_with_the_grading(self):
        with mock.patch.object(GRADE, "_ends", 5), mock.patch.object(STACK, "_iii") as iii:
            iii.return_value.returncode = 0
            GRADE._compose(47100, "compose::down", "api")
        self.assertEqual((iii.call_args[0][-2:], iii.call_args[1]), (("--timeout-ms", "5000"), {"timeout": 35}))

    # The store

    def test_the_store_is_not_read_once_the_delivery_runs(self):
        real = self.up

        def up(*args):
            if self.private.exists():
                shutil.rmtree(self.private)
            return real(*args)

        with mock.patch.object(STACK, "up", up):
            got = self.grade(self.snapshot({"api": {"worker": "path://api"},
                                            "b": {"worker": "path://api", "start_after": ["api"]}}))
        self.assertEqual((got["stage"], set(got["areas"].values()), len(self.starts)), ("graded", {1}, 2))


if __name__ == "__main__":
    unittest.main()
