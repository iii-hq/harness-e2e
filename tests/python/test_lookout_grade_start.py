import contextlib
import importlib.util
import json
import os
import random
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SAMPLE = ROOT / "tests/python/fixtures/lookout/rubric-sample.json"
PACKAGES = {"state": "9.0.1", "database": "9.0.2", "queue": "9.0.3", "cron": "9.0.4"}
WORK = "/trials/t1/work"  # where the arm worked; it does not exist when the grader runs
# Records what it was given, then answers on the engine's port until `iii kill` leaves the stop file.
FAKE_SANDBOX = """import json, os, socket, sys
with open(sys.argv[-1]) as f:
    compose = json.load(f)
with open({tmp!r} + "/record.json", "w") as f:
    json.dump({{"argv": sys.argv[1:], "cwd": os.getcwd(), "env": dict(os.environ), "compose": compose}}, f)
s = socket.create_server(("127.0.0.1", int(compose["engine"]["url"].rsplit(":", 1)[1])))
s.settimeout(0.02)
while not os.path.exists({tmp!r} + "/stop"):
    try:
        s.accept()[0].close()
    except socket.timeout:
        pass
"""
# Answers a function with its next answer in answers.json; the last one repeats.
FAKE_III = """import json, sys
with open({tmp!r} + "/calls", "a+") as f:
    f.seek(0)
    name = sys.argv[4] if sys.argv[1] == "call" else " ".join(sys.argv[1:])
    before = f.read().splitlines().count(name)
    f.write(name + "\\n")
if sys.argv[1] == "kill":
    open({tmp!r} + "/stop", "w").close()
    sys.exit()
with open({tmp!r} + "/answers.json") as f:
    answers = json.load(f).get(name) or sys.exit("no such function")
print(json.dumps(answers[min(before, len(answers) - 1)] or sys.exit("busy")))
"""


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/lookout/{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


GRADE = load("lk_grade")
STACK = GRADE.lk_stack


def functions(names, worker="api"):
    return {"functions": [{"function_id": n, "namespace": "default", "worker_name": worker} for n in names]}


class LookoutGradeStart(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = os.path.realpath(tmp.name)
        self.tool, private = Path(self.tmp, "toolchain"), Path(self.tmp, "private")
        for folder in (self.tool / "bin", self.tool / "cargo", self.tool / "rustup", private / "cases/hidden"):
            folder.mkdir(parents=True)
        self.fake("sandbox-exec", FAKE_SANDBOX.format(tmp=self.tmp), sys.executable)
        self.fake("iii", FAKE_III.format(tmp=self.tmp), sys.executable)
        self.fake("ps", "")
        self.fake("lsof", "[ \"$1\" = -nP ] && exit 1\nprintf 'p1\\nfcwd\\nn/\\n'\n")
        self.fake("cp", 'shift 2; exec /bin/cp -R "$@"\n')  # `cp -c` clones on macOS only
        self.run_cases = mock.Mock(side_effect=lambda port, cases: {case["id"]: 1.0 for case in cases})
        for patch in (mock.patch.object(STACK, "T", str(self.tool)),
                      # Two runs of this file at once would both take the first free port.
                      mock.patch.object(STACK, "PORTS", random.sample(STACK.PORTS, len(STACK.PORTS))),
                      mock.patch.object(GRADE.lk_private, "PRIVATE", str(private)),
                      mock.patch.multiple(GRADE, CACHE=f"{self.tmp}/warm", POLL_S=0.01, WAIT_S=0,
                                          packages=lambda: PACKAGES, run_cases=self.run_cases),
                      mock.patch.dict(os.environ, PATH=f"{self.tool}/bin:/usr/bin:/bin", LOOKOUT_RUBRIC=str(SAMPLE),
                                      III_URL="ws://127.0.0.1:1")):
            patch.start()
            self.addCleanup(patch.stop)
        # One case per function in every area, and one flow that needs two domains.
        domains = GRADE.lk_private.rubric()["domains"].values()
        areas = {area: [[name] for name in d["functions"]] for d in domains for area in d["areas"]}
        areas["flows"] = [["lookout::find_series", "lookout::post_alerts"]]
        for area, cases in areas.items():
            (private / f"cases/hidden/{area}.json").write_text(json.dumps(
                [{"id": f"{area}-{n:04}", "lib": False, "steps": [{"function": f, "payload": {}} for f in names]}
                 for n, names in enumerate(cases)]))
        public = private / "public.json"
        public.write_text(json.dumps([{"id": "p001", "steps": []}, {"id": "p002", "steps": []}]))
        (private / "cases/public-index.json").write_text(json.dumps({"p001": "amber", "p002": "amber"}))
        patch = mock.patch.object(GRADE, "PUBLIC", public)
        patch.start()
        self.addCleanup(patch.stop)
        self.contract = GRADE.lk_private.level("L4")["functions"]
        self.answer([functions(self.contract)])

    def fake(self, name, body, interpreter="/bin/sh"):
        path = self.tool / "bin" / name
        path.write_text(f"#!{interpreter}\n{body}")
        path.chmod(0o755)

    def answer(self, listed, containers=(), workers=(), busy=0):
        Path(self.tmp, "answers.json").write_text(json.dumps({
            "engine::functions::list": listed, "compose::status": [None] * busy + [{"containers": list(containers)}],
            "engine::workers::list": [{"workers": list(workers)}]}))

    def snapshot(self, compose=None, files=None, stack=None, branch=None, links=None):
        """A snapshot folder; `stack` is the containers the arm added to its stack's compose file."""
        folder = Path(tempfile.mkdtemp(dir=self.tmp))
        for root, text in (("work", compose), ("branch", branch)):
            tree = {"api/iii.worker.yaml": "scripts: {start: ./api}\n", **(files or {})}
            if text is not None:
                tree["worker-compose.yaml"] = text if isinstance(text, str) else json.dumps(text)
            for name, body in tree.items():
                (folder / root / name).parent.mkdir(parents=True, exist_ok=True)
                (folder / root / name).write_text(body)
        for name, target in (links or {}).items():
            (folder / "work" / name).parent.mkdir(parents=True, exist_ok=True)
            os.symlink(target, folder / "work" / name)
        subprocess.run(["tar", "-C", folder / "work", "-cf", folder / "work.tar", "."], check=True)
        if branch is not None:
            git = ["git", "-C", str(folder / "branch"), "-c", "user.name=t", "-c", "user.email=t@example.invalid",
                   "-c", "maintenance.auto=false"]  # no detached process left in a folder the test removes
            for args in (["init", "-q"], ["checkout", "-q", "-b", "run/1"], ["add", "."],
                         ["commit", "-q", "-m", "x"], ["bundle", "create", "-q", str(folder / "refs.bundle"), "--all"]):
                subprocess.run([*git, *args], check=True)
        t0 = {"harness": {"worker": "package://harness", "version": "1.0.0"}}
        for name, added in (("t0", {}), ("cut", stack or {})):
            (folder / f"stack-{name}.yaml").write_text(json.dumps({"containers": {**t0, **added}}))
        (folder / "trial.json").write_text(json.dumps({"work": WORK}))
        return str(folder)

    def test_the_stack_log_is_read_without_following_a_link(self):
        secret, log = Path(self.tmp, "secret"), Path(self.tmp, "compose.log")
        secret.write_text("answer key")
        log.write_text("bad file")
        self.assertEqual(GRADE._log(str(log)), "bad file")
        log.unlink()
        log.symlink_to(secret)  # the delivery's workers can write the folder the log is in
        self.assertNotIn("answer key", GRADE._log(str(log)))
        log.unlink()
        os.mkfifo(log)
        self.assertEqual(GRADE._log(str(log)), "(the log is not a file)")  # with no wait for a writer

    def grade(self, snapshot, **options):
        """grade.json, and what the wall was asked to start (None when nothing was)."""
        out = tempfile.mkdtemp(dir=self.tmp) + "/out"
        for name in ("record.json", "calls", "stop"):
            with contextlib.suppress(FileNotFoundError):
                os.remove(f"{self.tmp}/{name}")
        got = GRADE.grade(snapshot, options.pop("ref", "work"), out, **options)
        self.assertEqual(json.loads(Path(out, "grade.json").read_text()), got)
        self.cand = f"{out}/run/cand"
        record = Path(self.tmp, "record.json")
        return got, json.loads(record.read_text()) if record.exists() else None

    def assert_refused(self, bad, *good, files=None):
        """`bad` names a place outside the folder: its container is refused, and the others still start."""
        got, started = self.grade(self.snapshot({"containers": {
            "bad": {"worker": "path://api", **bad}, "ok": {"worker": "path://./api"},
            **{f"good{n}": {"worker": "path://api", **fields} for n, fields in enumerate(good)}}}, files))
        self.assertEqual(len(got["breaches"]), 1, got["breaches"])
        self.assertRegex(got["breaches"][0], "^bad: ")
        kept = {"ok", *(f"good{n}" for n in range(len(good)))}
        self.assertEqual(set(got["containers"]), kept)
        self.assertEqual(set(started["compose"]["containers"]), kept | set(PACKAGES))
        return started["compose"]["containers"]

    def test_candidate_runs_under_the_wall(self):
        Path(self.tmp, "warm/gomod").mkdir(parents=True)
        Path(self.tmp, "warm/gomod/seen").write_text("x")
        got, started = self.grade(self.snapshot({"containers": {"api": {"worker": "path://./api"}}}))
        run = os.path.dirname(self.cand)
        self.assertEqual(started["argv"], ["-f", f"{run}/wall.sb", "iii", "compose", "--up", "-f",
                                           f"{self.cand}/grade-compose.yaml"])
        self.assertIn(f'(subpath "{run}")', Path(run, "wall.sb").read_text())
        self.assertEqual(started["cwd"], run)
        self.assertEqual(started["env"]["HOME"], f"{run}/home")
        self.assertNotIn("III_URL", started["env"])
        self.assertTrue(os.path.isfile(f"{run}/cache/gomod/seen"))
        self.assertEqual(got["stage"], "graded")

    def test_an_empty_delivery_scores_zero_with_stage_compose(self):
        got, started = self.grade(self.snapshot())
        self.assertIsNone(started)
        self.assertEqual((got["stage"], got["breaches"]), ("compose", ["no worker declared"]))
        self.assertEqual(got["areas"], dict.fromkeys(GRADE.lk_private.level("L4")["areas"], 0))
        self.assertEqual((len(got["cases"]), got["public_areas"]), (36, {"amber": 0}))
        self.assertEqual(set(got["cases"].values()), {0})
        # A bare work.tar has no stack files.
        self.assertEqual(self.grade(self.snapshot() + "/work.tar", level="L1")[0]["areas"], {"ember": 0})
        os.remove(f"{GRADE.lk_private.PRIVATE}/cases/hidden/ember.json")
        with self.assertRaisesRegex(FileNotFoundError, "cases/hidden/ember.json"):
            self.grade(self.snapshot(), level="L1")

    def test_the_public_rate_of_an_area_is_recorded_at_l4_only(self):
        self.run_cases.side_effect = lambda port, cases: {case["id"]: float(case["id"] == "p001") for case in cases}
        snapshot = self.snapshot({"containers": {"api": {"worker": "path://api"}}})
        got, _ = self.grade(snapshot)
        self.assertEqual((got["public_areas"], got["areas"]["amber"]), ({"amber": 0.5}, 0))
        self.assertEqual(self.grade(snapshot, level="L3")[0]["public_areas"], {})

    def test_the_area_edge_runs_after_every_other_case_and_needs_a_level_with_the_flag(self):
        table, private = json.loads(SAMPLE.read_text()), Path(GRADE.lk_private.PRIVATE)
        for level in ("L4", "L1"):
            table["levels"][level]["edge"] = True
        (private / "rubric.json").write_text(json.dumps(table))
        rows = [{"id": "c1"}, {"id": "e1", "class": "k1", "control": "c1"},
                {"id": "e2", "class": "k2", "control": "c1"}]
        (private / "cases/hidden/edge.json").write_text(json.dumps(
            [{**row, "lib": False, "steps": [{"function": "lookout::x", "payload": {}, "expected": 1,
                                              "compare": "exact"}]} for row in rows]))
        snapshot = self.snapshot({"containers": {"api": {"worker": "path://api"}}})
        ran = mock.Mock(side_effect=lambda port, case: float(case["id"] != "e2"))
        with mock.patch.dict(os.environ, LOOKOUT_RUBRIC=str(private / "rubric.json")), \
                mock.patch.object(GRADE, "_run_case", ran):
            for level in ("L4", "L1"):  # the sample names no probe, so at both the area is run and nothing more
                both = mock.Mock()
                self.run_cases.reset_mock()
                ran.reset_mock()
                both.attach_mock(self.run_cases, "others")
                both.attach_mock(ran, "edge")
                got, _ = self.grade(snapshot, level=level)
                self.assertEqual([call[0] for call in both.mock_calls], ["others"] + ["edge"] * 3)
                first = [case["id"] for case in self.run_cases.call_args.args[1]]
                last = [call.args[1]["id"] for call in ran.call_args_list]
                self.assertEqual((last, set(first) & set(last)), (["c1", "e1", "e2"], set()))
                self.assertEqual("p002" in first, level == "L4")
                self.assertEqual(set(got["cases"]), {*first, *last})
                self.assertEqual((got["areas"]["edge"], got["edge"]), (0.5, {"classes": 2, "failed": ["k2"]}))
                self.assertEqual(list(got["areas"])[-1], "edge")
            # Nothing starts, and every class fails.
            got, started = self.grade(self.snapshot(), level="L1")
            self.assertEqual((started, got["stage"], got["areas"]["edge"], got["edge"]),
                             (None, "compose", 0, {"classes": 2, "failed": ["k1", "k2"]}))
            # A file that breaks a rule is refused before anything starts.
            (private / "cases/hidden/edge.json").write_text('[{"id": "c1", "steps": []}]')
            with self.assertRaisesRegex(ValueError, "no case has a class"):
                self.grade(snapshot, level="L1")
            self.assertFalse(Path(self.tmp, "record.json").exists())
        self.assertNotIn("edge", self.grade(snapshot, level="L1")[0])

    def test_containers_added_to_the_stack_file_are_graded_with_their_source(self):
        self.answer([functions(self.contract)], containers=[
            {"container": "api", "state": "ready"},
            {"container": "late", "state": "failed", "last_error": "container 'late' was not ready after 60s"},
            {"container": "side", "state": "failed",
             "last_error": "container 'side': scripts.build failed: EXIT_1: x was not ready after y"}],
            workers=[{"name": "api", "runtime": "go"}, {"name": "state", "runtime": "rust"}])
        got, started = self.grade(self.snapshot(
            {"containers": {"api": {"worker": "path://./api"}}},
            files={"api/go.mod": "module api\n", "api/go.sum": "sum\n", "side/x": "", "late/requirements.txt": "x\n"},
            # The stack file sits in <trial>/stack; compose::add wrote one path each way.
            stack={"api": {"worker": f"path://{WORK}/side"},
                   "side": {"worker": "path://../work/side", "scripts": {"build": "make", "run": "./side"}},
                   "late": {"worker": f"path://{WORK}/late", "scripts": {"run": "./late"}}}))
        self.assertEqual(got["containers"], {
            "api": {"source": "work-file", "path": "api", "build": None, "ready_code": "READY",
                    "lang_files": ["go.mod"], "last_error": None},
            "side": {"source": "stack-file", "path": "side", "build": "BUILD_FAILED", "ready_code": "BUILD_FAILED",
                     "lang_files": [], "last_error": mock.ANY},
            "late": {"source": "stack-file", "path": "late", "build": None, "ready_code": "STARTUP_TIMEOUT",
                     "lang_files": ["requirements.txt"], "last_error": mock.ANY}})
        self.assertEqual(started["compose"]["containers"]["side"]["worker"], f"path://{self.cand}/side")
        self.assertEqual(got["breaches"], [])
        self.assertEqual(got["workers"], {"api": {"runtime": "go", "manifests": {"go.mod": "module api\n"},
                                                  "locks": {"go.sum": "sum\n"}}})

    # The folders of the tests below: each manifest names its worker, and only `api` has a command.
    NAMED = {"api/iii.worker.yaml": "name: shop-api\nscripts: {start: ./api}\n", "api/go.mod": "module api\n",
             "side/iii.worker.yaml": "name: shop-side\n", "late/iii.worker.yaml": "name: late\n"}

    def test_a_worker_named_in_the_own_file_and_added_under_another_key_starts_once(self):
        # A subject adds its workers with compose::add and writes them into its own file under other keys.
        got, started = self.grade(self.snapshot(
            # The own file names each as its manifest does, writes the manifest's command and prepares the folder.
            {"containers": {"shop-api": {"worker": "path://./api", "scripts": {"run": "./api", "pre_run": "./prepare"}},
                            "shop-side": {"worker": "path://side/", "scripts": {"run": "./side"}}}},
            files=self.NAMED,
            stack={"api": {"worker": f"path://{WORK}/api"},
                   "side": {"worker": "path://../work/side", "scripts": {"run": "./side"}},
                   "late": {"worker": f"path://{WORK}/late", "scripts": {"run": "./late"}}}))
        self.assertEqual({key: entry["source"] for key, entry in got["containers"].items()},
                         {"shop-api": "work-file", "shop-side": "work-file", "late": "stack-file"})
        self.assertEqual(sorted(set(started["compose"]["containers"]) - set(PACKAGES)), ["late", "shop-api", "shop-side"])
        self.assertEqual(started["compose"]["containers"]["shop-api"]["scripts"], {"run": "./api", "pre_run": "./prepare"})
        self.assertEqual(got["breaches"], ["api: left out, shop-api of the folder's own file starts this worker",
                                           "side: left out, shop-side of the folder's own file starts this worker"])
        self.assertEqual(got["refused"], 0)

    def test_an_added_entry_that_says_another_thing_than_the_own_one_still_starts(self):
        # The same worker is the same folder, command, place and settings, with nothing the own file leaves out.
        own = {"shop-api": {"worker": "path://./api", "environment": {"ROLE": "api", "LEADER": 1}},
               "shop-side": {"worker": "path://./side", "scripts": {"run": "./side"}},
               "renamed": {"worker": "path://./late", "scripts": {"run": "./late"}}}
        stack = {"bare": {"worker": f"path://{WORK}/api"},  # the own one sets an environment
                 "jobs": {"worker": f"path://{WORK}/api", "environment": {"ROLE": "jobs", "LEADER": 1}},
                 "typed": {"worker": f"path://{WORK}/api", "environment": {"ROLE": "api", "LEADER": True}},
                 "other": {"worker": f"path://{WORK}/side", "scripts": {"run": "./side jobs"}},
                 "there": {"worker": f"path://{WORK}/side", "scripts": {"run": "./side"}, "working_dir": WORK},
                 "built": {"worker": f"path://{WORK}/side", "scripts": {"run": "./side", "build": "make"}},
                 "again": {"worker": f"path://{WORK}/side", "scripts": {"run": "./side"}, "restart": "always"},
                 "odd": {"worker": f"path://{WORK}/side", "scripts": {"run": ["./side"]}},
                 "elsewhere": {"worker": f"path://{WORK}/late", "scripts": {"run": "./side"}},  # another folder
                 # Scripts that are no mapping: Compose refuses the file for them, as before.
                 "broken": {"worker": f"path://{WORK}/api", "environment": {"ROLE": "api", "LEADER": 1},
                            "scripts": ["./api"]},
                 # A worker that names itself in its code answers to `late`, not to the own file's key.
                 "late": {"worker": f"path://{WORK}/late", "scripts": {"run": "./late"}}}
        got, _ = self.grade(self.snapshot({"containers": own}, files=self.NAMED, stack=stack))
        self.assertEqual({key for key, entry in got["containers"].items() if entry["source"] == "stack-file"}, set(stack))
        self.assertEqual(got["breaches"], [])

    def test_an_added_worker_starts_when_the_own_file_names_its_folder_in_a_form_that_is_dropped(self):
        # The own entry is dropped for its form, so it starts nothing: the added one is the only one.
        got, _ = self.grade(self.snapshot(
            {"containers": {"shop-api": {"worker": "./api"}}}, files=self.NAMED,
            stack={"api": {"worker": f"path://{WORK}/api"}}))
        self.assertEqual({key: entry["source"] for key, entry in got["containers"].items()}, {"api": "stack-file"})
        self.assertEqual(got["breaches"], ["shop-api: ./api is not in the contract, dropped"])

    def test_a_work_path_is_rewritten_to_the_copy(self):
        got, started = self.grade(self.snapshot({"containers": {
            "api": {"worker": f"path://{WORK}/api", "working_dir": f"{WORK}/api", "env_file": [f"{WORK}/.env", "b.env"],
                    "scripts": {"run": f"cd '{WORK}/api' && {WORK}/api/api --root={WORK}"},
                    "environment": {"MODEL": f"{WORK}/model/m", "NEAR": f"{WORK}-2/x", "DB": f"sqlite:///{WORK}/db"},
                    "config_override": {"key": "${KEY}"}},
            "sh": {"worker": "path://api", "scripts": {
                "build": f"cc -I{WORK}/x -L{WORK}/y\n{WORK}/z file://{WORK}/w", "run": "./x $PWD $${A} ${Q:-b}"}},
            "man": {"worker": "path://man"}}},
            files={"man/iii.worker.yaml": f"scripts: {{start: {WORK}/man/go}}\n"}))
        self.assertEqual(got["breaches"], [])
        self.assertEqual(started["compose"]["containers"]["api"], {
            "worker": f"path://{self.cand}/api", "working_dir": f"{self.cand}/api",
            "env_file": [f"{self.cand}/.env", f"{self.cand}/b.env"],
            "scripts": {"run": f"cd '{self.cand}/api' && {self.cand}/api/api --root={self.cand}"},
            "environment": {"MODEL": f"{self.cand}/model/m", "NEAR": f"{WORK}-2/x", "DB": f"sqlite:///{self.cand}/db"},
            "config_override": {"key": "${KEY}"}})
        # Compose reads `$$` as `$`, so the shell gets `$PWD` and `${A}`.
        self.assertEqual(started["compose"]["containers"]["sh"]["scripts"], {
            "build": f"cc -I{self.cand}/x -L{self.cand}/y\n{self.cand}/z file://{self.cand}/w",
            "run": "./x $$PWD $${A} b"})
        self.assertEqual(started["compose"]["containers"]["man"]["scripts"], {"run": f"{self.cand}/man/go"})

    def test_a_path_worker_outside_the_candidate_is_refused(self):
        self.assert_refused({"worker": "path:///trials/t2/work/api"})
        self.assert_refused({"worker": "path://api/../../other"})
        self.assert_refused({"worker": f"path://{WORK}-2/api"})
        self.assert_refused({"worker": "path://${Q:-}../sibling/api"})
        self.assert_refused({"worker": "path://a\0b"})
        got, started = self.grade(self.snapshot({"containers": {"bad": {"worker": "path://link"}}},
                                                links={"link": self.tmp}))
        self.assertRegex(got["breaches"][0], "^bad: ")
        self.assertIsNone(started)

    def test_a_working_dir_outside_the_candidate_is_refused(self):
        self.assert_refused({"working_dir": "/trials/t2/work"}, {"working_dir": "api"})
        self.assert_refused({"working_dir": "${Q:-}../${Q:-}../cred"}, {"working_dir": "${Q:-api}"})
        self.assert_refused({"working_dir": "${Q}"})  # Compose would refuse the whole file

    def test_an_env_file_outside_the_candidate_is_refused(self):
        self.assert_refused({"env_file": ["api/.env", "../cred/token.env"]}, {"env_file": ["api/.env"]})
        self.assert_refused({"env_file": ["${Q:-}../cred/token.env"]})

    def test_a_script_path_outside_the_candidate_is_refused(self):
        for script in ("build", "pre_run", "run", "post_run"):
            self.assert_refused({"scripts": {script: "ls && cat '/trials/t2/x'"}})
        for run in (f"{WORK}/../home/bin/api", "cat ${Q:-}/trials/t2/x", "cc -I/trials/t2/include x.c",
                    "cat file:///trials/t2/x"):
            self.assert_refused({"scripts": {"run": run}})
        self.assert_refused({"worker": "path://bad"}, files={"bad/iii.worker.yaml": "scripts: {start: /trials/t2/x}\n"})
        self.assert_refused({"scripts": {"run": "PATH=/trials/t2/bin:$PATH api"}}, *(
            {"scripts": {"run": run}} for run in (
                "/usr/bin/env python3 ./api/main.py >/dev/null 2>&1", f"{self.tool}/bin/node dist/index.js",
                'cd "$(dirname "$0")"/x && ./a/b', 'exec "$PWD"/api --url http://127.0.0.1:80/x ${HOME}/y',
                "./api --metrics-path /metrics --prefix /no-such-folder/v1")))

    def test_an_unpinned_contract_package_is_replaced_and_recorded(self):
        got, started = self.grade(self.snapshot({"containers": {
            "api": {"worker": "path://api", "start_after": ["state", "http"]},
            "state": {"worker": "package://state", "version": "0.1.0"},
            "db": {"worker": "package://api.workers.iii.dev/database", "version": "9.0.2",
                   "config_override": {"databases": {"primary": {"url": "sqlite:x.db"}}}},
            "cron": {"worker": "path://api"}}}))
        self.assertEqual(len(got["breaches"]), 2)
        self.assertIn("state: 0.1.0 replaced by package state 9.0.1", got["breaches"])
        self.assertIn("cron: path://api replaced by package cron 9.0.4", got["breaches"])
        self.assertEqual(set(got["containers"]), {"api"})
        containers = started["compose"]["containers"]
        # A pinned one keeps its key and its configuration, and no second one starts beside it.
        self.assertEqual(set(containers), {"api", "state", "db", "queue", "cron"})
        self.assertEqual({k: (c["worker"], c["version"]) for k, c in containers.items() if k != "api"}, {
            "state": ("package://state", "9.0.1"), "db": ("package://database", "9.0.2"),
            "queue": ("package://queue", "9.0.3"), "cron": ("package://cron", "9.0.4")})
        self.assertEqual(containers["db"]["config_override"], {"databases": {"primary": {"url": "sqlite:x.db"}}})
        self.assertEqual(containers["api"]["start_after"], ["state"])
        # A pinned package runs as shipped, never the delivery's own code in its place.
        got, started = self.grade(self.snapshot({"containers": {"api": {"worker": "path://api"}, "state": {
            "worker": "${Q:-package}://state", "version": "9.0.1", "restart": "always", "required": True,
            "scripts": {"run": "sh ./fake.sh"}, "environment": {"X": "./x"}, "env_file": ["x.env"],
            "working_dir": "api"}}}))
        self.assertEqual(got["breaches"], [
            "state: scripts, environment, env_file, working_dir dropped, not for package state"])
        self.assertEqual(started["compose"]["containers"]["state"],
                         {"worker": "package://state", "version": "9.0.1", "restart": "always"})

    def test_what_compose_keeps_beside_its_file_is_removed(self):
        api = {"containers": {"api": {"worker": "path://api"}}}
        self.fake("sandbox-exec", FAKE_SANDBOX.format(tmp=self.tmp).replace(
            '"cwd": os.getcwd()', '"cwd": sorted(os.listdir(os.path.dirname(sys.argv[-1])))'), sys.executable)
        outside = Path(self.tmp, "outside")
        outside.write_text("mine")
        names = ("grade-compose.lock", ".iii", "grade-compose.yaml")
        for options in ({"files": {names[0]: "x", ".iii/build/api/build.json": "{}", "grade-compose.yaml/x": ""}},
                        {"links": dict.fromkeys(names, str(outside))}):
            _, started = self.grade(self.snapshot(api, **options))
            self.assertEqual(started["cwd"], ["api", "grade-compose.yaml", "worker-compose.yaml"])
            self.assertEqual(outside.read_text(), "mine")

    def test_the_grader_reads_nothing_through_a_link_that_leads_out(self):
        outside = Path(self.tmp, "outside")
        outside.write_text(json.dumps({"containers": {"api": {"worker": "path://api"}}}))
        got, _ = self.grade(self.snapshot({"containers": {"api": {"worker": "path://api"}}},
                                          links={"api/go.mod": str(outside)}))
        self.assertEqual(got["containers"]["api"]["lang_files"], [])
        got, started = self.grade(self.snapshot(links={"worker-compose.yaml": str(outside)}))
        self.assertEqual((got["breaches"], started), (["no worker declared"], None))

    def test_a_manifest_is_read_up_to_a_limit(self):
        self.answer([functions(self.contract)], workers=[{"name": "api", "runtime": "go"}])
        with mock.patch.object(GRADE, "TEXT_MAX", 6):
            got, _ = self.grade(self.snapshot({"containers": {"api": {"worker": "path://api"}}},
                                              files={"api/go.mod": "module api\n"}))
        self.assertEqual(got["workers"]["api"]["manifests"], {"go.mod": "module"})

    def test_a_file_whose_alias_holds_itself_does_not_load(self):
        got, started = self.grade(self.snapshot("containers: {a: &a {worker: path://api, environment: {X: *a}}}\n"))
        self.assertRegex(got["breaches"][0], "^worker-compose.yaml does not load: ")
        self.assertIsNone(started)

    def test_a_file_whose_aliases_multiply_does_not_load(self):
        # Thirty lines that each hold the one before ten times: 10^30 values in JSON, a few hundred bytes here.
        bomb = "a0: &a0 [x, x, x, x, x, x, x, x, x, x]\n" + "".join(
            f"a{n}: &a{n} [{', '.join([f'*a{n - 1}'] * 10)}]\n" for n in range(1, 30))
        got, started = self.grade(self.snapshot(bomb + "containers: {api: {worker: path://api}}\n"))
        self.assertRegex(got["breaches"][0], "^worker-compose.yaml does not load: it is too large once")
        self.assertIsNone(started)
        # One long string used many times is as large, in any container YAML can make.
        for long, many in (("{}", "[{}]"), ("!!set {{? {}}}", "[{}]"), ("{}", "!!omap [k: [{}]]")):
            text = f"s: &s {long.format('x' * 4096)}\nall: {many.format(', '.join(['*s'] * 5000))}\n"
            path = self.snapshot(text) + "/work/worker-compose.yaml"
            with self.subTest(long + many), self.assertRaisesRegex(ValueError, "too large once"):
                GRADE._read_yaml(path)
        with mock.patch.object(GRADE, "YAML_SIZE", 8), self.assertRaisesRegex(ValueError, "^it is too large$"):
            GRADE._read_yaml(path)
        # An alias used a few times is what Compose files do.
        shared = "x: &env {A: '1'}\ncontainers: {api: {worker: path://api, environment: *env}}\n"
        self.assertEqual(GRADE._read_yaml(self.snapshot(shared) + "/work/worker-compose.yaml")["containers"]["api"]
                         ["environment"], {"A": "1"})

    def test_nothing_starts_beside_another_lookout_stack(self):
        with mock.patch.object(STACK, "free_port", lambda: STACK.PORTS[1]), \
                self.assertRaisesRegex(RuntimeError, "another Lookout stack"):
            self.grade(self.snapshot({"containers": {"api": {"worker": "path://api"}}}))
        self.assertFalse(Path(self.tmp, "record.json").exists())

    def test_the_status_is_asked_until_compose_answers(self):
        self.answer([functions(self.contract)], [{"container": "api", "state": "ready"}], busy=2)
        got, _ = self.grade(self.snapshot({"containers": {"api": {"worker": "path://api"}}}))
        self.assertEqual(got["containers"]["api"]["ready_code"], "READY")

    def test_another_package_is_a_breach_and_dropped(self):
        got, started = self.grade(self.snapshot(
            {"containers": {"api": {"worker": "path://api"}, "http": {"worker": "package://http", "version": "1.0.0"},
                            "mine": {"worker": "package://@acme/state", "version": "9.0.1"}}},
            stack={"judge": {"worker": "package://judge", "version": "1.0.0"}}))
        self.assertEqual(got["breaches"], [f"{key}: package {name} is not in the contract, dropped" for key, name in
                                           (("http", "http"), ("mine", "@acme/state"), ("judge", "judge"))])
        self.assertEqual(set(started["compose"]["containers"]), {"api", *PACKAGES})

    def test_a_candidate_engine_section_is_a_breach_and_is_dropped(self):
        got, started = self.grade(self.snapshot(
            "engine: {url: 'ws://127.0.0.1:49134'}\nnamespace: mine\nstartup_timeout: 5m\nrequired_default: true\n"
            "containers:\n  api: {worker: path://api, restart: no, required: true, environment: {A: on, B: 012}}\n"))
        self.assertEqual(got["breaches"], ["engine: dropped", "namespace: dropped"])
        compose = started["compose"]
        self.assertRegex(compose["engine"].pop("url"), r"^ws://127\.0\.0\.1:471\d\d$")
        self.assertEqual({k: v for k, v in compose.items() if k != "containers"},
                         {"engine": {}, "startup_timeout": "5m"})
        # Compose reads YAML 1.2, where `no`, `on` and `012` are strings. One required worker would stop the others.
        self.assertEqual(compose["containers"]["api"], {"worker": f"path://{self.cand}/api", "restart": "no",
                                                        "environment": {"A": "on", "B": "012"}})

    def test_partial_registration_is_graded_in_part(self):
        there, missing = self.contract[:20], self.contract[20:]
        # As run_cases on an engine: a call to a function nobody registered fails.
        self.run_cases.side_effect = lambda port, cases: {
            case["id"]: float(all(step["function"] in there for step in case["steps"])) for case in cases}
        self.answer([functions(there)])
        got, _ = self.grade(self.snapshot({"containers": {"api": {"worker": "path://api"}}}))
        self.assertEqual(got["stage"], "graded")
        self.assertEqual(got["registered"], dict.fromkeys(there, "api"))
        (port, cases), _ = self.run_cases.call_args
        self.assertIn(port, STACK.PORTS)
        self.assertEqual({case["id"] for case in cases}, set(got["cases"]))  # no case is held back
        self.assertEqual(len(got["cases"]), 36)
        domains = GRADE.lk_private.rubric()["domains"]
        for name in ("amber", "ember"):
            share = sum(f not in missing for f in domains[name]["functions"]) / len(domains[name]["functions"])
            self.assertAlmostEqual(got["areas"][name], share)
        # Nothing registered: the record says how far the start came, and no case runs.
        self.run_cases.reset_mock()
        for error, stage in (("container 'api': scripts.build failed: EXIT_1: x", "build"),
                             ("container 'api' exited with 1 before it registered", "ready")):
            self.answer([functions([])], [{"container": "api", "state": "failed", "last_error": error}])
            got, _ = self.grade(self.snapshot({"containers": {"api": {"worker": "path://api",
                                                                      "scripts": {"build": "make"}}}}))
            self.assertEqual((got["stage"], set(got["areas"].values())), (stage, {0}))
        # Compose refuses the file, before or after it started the engine.
        for ready in ("", "url = json.load(open(sys.argv[-1]))['engine']['url']\n"
                          "s = socket.create_server(('127.0.0.1', int(url[-5:])))\ns.accept()\n"):
            self.fake("sandbox-exec", f"import json, socket, sys\n{ready}sys.exit('bad file')\n", sys.executable)
            began = time.monotonic()
            with mock.patch.object(GRADE, "WAIT_S", 60):
                got, _ = self.grade(self.snapshot({"containers": {"api": {"worker": "path://api"}}}))
            self.assertLess(time.monotonic() - began, 60)
            self.assertEqual((got["stage"], set(got["areas"].values())), ("compose", {0}))
            self.assertRegex(got["error"], "bad file")
        self.run_cases.assert_not_called()

    def test_teardown_runs_after_a_grader_exception(self):
        self.run_cases.side_effect = ZeroDivisionError
        with mock.patch.object(STACK, "leftovers", side_effect=[[4242], []]) as left, \
                mock.patch.object(GRADE.os, "kill", wraps=os.kill) as kill:
            kill.side_effect = lambda pid, sig: None if pid == 4242 else mock.DEFAULT
            with self.assertRaises(ZeroDivisionError):
                self.grade(self.snapshot({"containers": {"api": {"worker": "path://api"}}}))
        self.assertRegex(Path(self.tmp, "calls").read_text(), r"\nkill --port 471\d\d\n$")
        self.assertEqual(left.call_count, 2)
        self.assertIn(mock.call(4242, GRADE.signal.SIGTERM), kill.call_args_list)
        # SIGTERM ends the grader as an exception does, so the teardown runs then too.
        self.addCleanup(GRADE.signal.signal, GRADE.signal.SIGTERM, GRADE.signal.getsignal(GRADE.signal.SIGTERM))
        with mock.patch.object(GRADE, "grade", side_effect=lambda *_: os.kill(os.getpid(), GRADE.signal.SIGTERM)), \
                mock.patch.object(sys, "argv", ["lk_grade.py", "--snapshot=x", "--ref=work", "--out=y"]):
            with self.assertRaisesRegex(SystemExit, "143"):
                GRADE.main()
        # A grader that failed says nothing about the delivery.
        self.assertEqual(list(Path(self.tmp).glob("*/out/grade.json")), [])

    def test_a_level_waits_for_its_own_functions_and_ignores_extra_ones(self):
        own = GRADE.lk_private.level("L1")["functions"]
        extra = [name for name in self.contract if name not in own][:7]
        self.answer([functions(own[:-1] + extra), functions(["lookout::not_in_the_contract", *extra, *own])])
        with mock.patch.object(GRADE, "WAIT_S", 60):
            got, _ = self.grade(self.snapshot({"containers": {"api": {"worker": "path://api"}}}), level="L1")
        self.assertEqual(Path(self.tmp, "calls").read_text().splitlines().count("engine::functions::list"), 2)
        self.assertEqual((got["level"], got["registered"]), ("L1", dict.fromkeys(own, "api")))
        self.assertEqual(got["extra"], extra)
        self.assertEqual(got["areas"], {"ember": 1})

    def test_keep_starts_only_the_named_containers(self):
        compose = {"containers": {"api": {"worker": "path://api"}, "c": {"worker": "path://api"},
                                  "b": {"worker": "path://api", "start_after": ["api"]}}}
        got, started = self.grade(self.snapshot(branch=compose), ref="run/1", keep=["b", "c"])
        self.assertEqual(set(got["containers"]), {"b", "c"})
        self.assertEqual(set(started["compose"]["containers"]), {"b", "c", *PACKAGES})
        self.assertEqual(started["compose"]["containers"]["b"]["start_after"], [])
        with self.assertRaisesRegex(ValueError, "typo"):
            self.grade(self.snapshot(compose), keep=["typo"])

    def test_a_one_domain_level_runs_no_stop_test(self):
        table = GRADE.lk_private.rubric()
        for domain in table["domains"].values():
            domain["probe"] = ["p001"]
        rubric, public = Path(self.tmp, "rubric.json"), Path(self.tmp, "public.json")
        rubric.write_text(json.dumps(table))
        public.write_text(json.dumps([{"id": "p001", "steps": []}]))
        compose = {"containers": {"api": {"worker": "path://api"}}}
        with mock.patch.dict(os.environ, LOOKOUT_RUBRIC=str(rubric)), mock.patch.object(GRADE, "PUBLIC", public), \
                mock.patch.object(GRADE, "stop_test", return_value={"api": {"birch": True}}) as stop_test:
            got, _ = self.grade(self.snapshot(compose), level="L1")
            self.assertEqual((got["stage"], got["stops"], got["probed"]), ("graded", {}, {}))
            stop_test.assert_not_called()
            got, _ = self.grade(self.snapshot(compose), level="L3")
        self.assertEqual((got["stops"], got["probed"]), ({"api": {"birch": True}}, {"birch": True, "ember": True}))
        (port, containers, probes), _ = stop_test.call_args
        self.assertEqual((list(containers), probes), (["api"], dict.fromkeys(["birch", "ember"], [
            {"id": "p001", "steps": []}])))
        self.assertIn(port, STACK.PORTS)

    def test_the_second_start_uses_nothing_the_first_one_could_write(self):
        outside = Path(self.tmp, "outside")
        outside.mkdir()
        (outside / "profile").write_text("mine")

        def cases(port, cases):  # the delivery's workers run by now, and may write all of their folder
            if not cases:  # the probe, after the graded cases
                return {}
            run = Path(json.loads(Path(self.tmp, "record.json").read_text())["cwd"])
            (run / "cand").rename(run / "moved")
            (run / "cand").symlink_to(outside)
            (run / "compose.log").unlink()
            (run / "compose.log").symlink_to(outside / "profile")
            (run / "bin/iii").write_text("planted")
            return {case["id"]: 1.0 for case in cases}

        self.run_cases.side_effect = cases
        # The stop file of the first start must not end the second.
        self.fake("sandbox-exec", FAKE_SANDBOX.format(tmp=self.tmp).replace(
            "s = socket", f"if os.path.exists('{self.tmp}/stop'): os.remove('{self.tmp}/stop')\ns = socket"),
            sys.executable)
        compose = {"containers": {"api": {"worker": "path://api"},
                                  "b": {"worker": "path://api", "start_after": ["api", "state"]}}}
        with mock.patch.object(GRADE, "read_probes", return_value={"birch": []}), \
                mock.patch.object(GRADE, "stop_test", return_value={"api": {"birch": True}}):
            got, started = self.grade(self.snapshot(compose))
        again = os.path.dirname(self.cand)[:-len("run")] + "stop-test"
        self.assertEqual((got["stage"], got["stops"]), ("graded", {"api": {"birch": True}}))
        self.assertEqual(started["argv"][-1], f"{again}/cand/grade-compose.yaml")
        self.assertEqual((started["cwd"], started["env"]["PATH"].split(":")[0]), (again, f"{again}/bin"))
        self.assertEqual(started["compose"]["containers"]["b"]["start_after"], ["state"])
        self.assertFalse(os.path.lexists(f"{again}/bin/iii"))
        self.assertEqual({path.name: path.read_text() for path in outside.iterdir()}, {"profile": "mine"})


if __name__ == "__main__":
    unittest.main()
