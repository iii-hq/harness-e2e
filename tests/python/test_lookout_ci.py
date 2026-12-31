"""The CI entry of the Lookout grader. No docker, no network, no root: the commands and the clock are fakes."""
import contextlib
import importlib.util
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SAMPLE = ROOT / "tests/python/fixtures/lookout/rubric-sample.json"
SEED = "b35d2007af149da8e22a8f25591ac1c13929b47f60cca7477c253059537734bd"
L4_SEED = "1544a1673cf49ede330b5ff352eb03ae300093f85cda2fc5d39eb66adada13cd"
R2_SEED = "a9397223f0518d59fd075ec290ec68d07e0873660e05705d4296954ce52db421"
U2_SEED = "f756ee2dd7dcdeaa8c389b6213b6f932ed38a533e63e59c36af649ece7f0fcf7"
U4_SEED = "c15e6b6719a1bb25b64f3cc552499bbef7561ac1cf55bba52db2e7c615d17749"
# The Rust runner pins the same four files and the same digest.
VECTOR = {"stack-cut.yaml": b"containers: {}\n", "stack-t0.yaml": b"containers: {}\n",
          "trial.json": b'{"work": "/runs/r1/agent", "stack_dir": "/runs/r1/stack"}', "work.tar": b"not a tar\n"}
VECTOR_SHA256 = "b2896d6808009a68ca7d95406fe2a66420c1e589b047c9654933097ae6b19326"
FIELDS = {"schema", "level", "stage", "functions", "areas", "built", "split_score", "language_score", "pass", "fail",
          "edge", "breaches", "grader"}
sys.path.insert(0, str(ROOT / "scripts/lookout"))
import lk_grade  # noqa: E402
import lk_private  # noqa: E402
import lk_score  # noqa: E402
import lk_stack  # noqa: E402

spec = importlib.util.spec_from_file_location("lk_ci", ROOT / "scripts/lookout/lk_ci.py")
CI = importlib.util.module_from_spec(spec)
spec.loader.exec_module(CI)
PIN = json.loads((ROOT / "scripts/lookout/ci.json").read_text())["store"]["cases"]["commit"]
L4_PIN = "2c01ff47376e4116fc7fd1d1ad18441e4b2e8c53"
U2_PIN = "69b7687e86af8342a24e73c91d2607bfcb036ab3"


class Case(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(os.path.realpath(tmp.name))
        self.patch(mock.patch.dict(os.environ))
        self.addCleanup(os.umask, os.umask(0o022))
        for name in ("LOOKOUT_ISOLATION", "LOOKOUT_RUBRIC", "LOOKOUT_PRIVATE", "LOOKOUT_DELIVERY_PATH", "GITHUB_TOKEN"):
            os.environ.pop(name, None)

    def patch(self, patch):
        self.addCleanup(patch.stop)
        return patch.start()


class Digests(Case):
    def test_the_seed_digest_is_the_contracts(self):
        for level, digest in (((), SEED), (("--level", "C2"), SEED), (("--level", "L4"), L4_SEED),
                              (("--level", "R2"), R2_SEED), (("--level", "U2"), U2_SEED),
                              (("--level", "U4"), U4_SEED)):
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(CI.main(["seed-digest", *level]), 0)
            self.assertEqual(out.getvalue(), digest + "\n")

    def test_a_cut_file_falls_back_to_the_level_that_grades_it_and_then_to_the_seed(self):
        fixtures, seed = ROOT / "tests/fixtures", ROOT / "scripts/lookout/seed"
        for level, name, path in (("C2", "TASK.md", fixtures / "lookout-c2"),
                                  ("C2", "contract/functions.json", fixtures / "lookout-c2"),
                                  ("L4", "TASK.md", fixtures / "lookout-l4"), ("L4", "contract/functions.json", seed),
                                  ("R2", "TASK.md", fixtures / "lookout-r2"),
                                  ("R2", "contract/functions.json", fixtures / "lookout-c2"),
                                  ("R2", "tests/public/cases.json", fixtures / "lookout-c2"),
                                  ("U2", "TASK.md", fixtures / "lookout-u2"),
                                  ("U2", "contract/functions.json", fixtures / "lookout-c2"),
                                  ("U2", "tests/public/cases.json", fixtures / "lookout-c2"),
                                  ("U4", "TASK.md", fixtures / "lookout-u4"),
                                  ("U4", "contract/functions.json", seed), ("U4", "tests/public/cases.json", seed)):
            with self.subTest(level=level, name=name):
                self.assertEqual(CI.cut_file(ROOT, level, name), path / name)

    def test_the_seed_of_the_repair_level_is_written_with_its_product(self):
        folder, product = self.tmp / "round/seed", ROOT / "tests/fixtures/lookout-r2"
        self.assertEqual(CI.main(["seed", "--level", "R2", str(folder)]), 0)
        files = [path.relative_to(product) for path in product.rglob("*")
                 if path.is_file() and "__pycache__" not in path.parts and path.name != ".DS_Store"]
        self.assertIn(Path("worker-compose.yaml"), files)
        for name in files:
            self.assertEqual((folder / name).read_bytes(), (product / name).read_bytes(), name)
        self.assertTrue((folder / "PRODUCT.md").is_file())
        with self.assertRaises(FileExistsError):
            CI.main(["seed", "--level", "R2", str(folder)])

    def test_the_repair_level_is_graded_as_the_default_on_the_same_slice(self):
        config = json.loads((ROOT / "scripts/lookout/ci.json").read_text())
        level = config["levels"]["R2"]
        self.assertEqual((level["cases"], level["graded_as"]), (config["store"]["cases"], config["level"]))
        self.assertTrue(0 <= level["baseline"] < 1)

    def test_the_default_unguided_level_alone_has_a_key_of_its_own(self):
        config = json.loads((ROOT / "scripts/lookout/ci.json").read_text())
        levels = config["levels"]
        self.assertEqual(levels["U2"], {"cases": {"branch": "cases-u2", "commit": U2_PIN}, "graded_as": "C2"})
        self.assertEqual(levels["U4"], {"cases": levels["L4"]["cases"], "graded_as": "L4"})
        self.assertEqual((levels["L4"]["cases"], config["grader"]), ({"branch": "cases-l4", "commit": L4_PIN}, 2))
        self.assertEqual(config["store"]["cases"],
                         {"branch": "cases", "commit": "ddca78b32731e66c4dee3d40b396708ef372b42d"})


class Watch(Case):
    """`docker` is a fake that writes what the grading container would."""

    def setUp(self):
        super().setUp()
        self.artifacts, self.result, self.work = (self.tmp / name for name in ("artifacts", "result", "work"))
        self.out = self.artifacts / "lookout"
        for folder in (self.out, self.result, self.tmp / "store"):
            folder.mkdir(parents=True)
        self.commands, self.sleeps = [], 0
        self.preflight = {"commit": PIN, "error": None}
        self.graded = {**CI.blank("C2", 11), "stage": "graded", "built": 0.5, "areas": {"one": 0.5}}
        self.deliver = self.hand_in
        os.environ.update(EXECUTION_KEY="k1", HARNESS_E2E_CAMPAIGN_GROUP_ID="case-lookout-build")
        self.patch(mock.patch.object(CI, "_run", self.run_command))
        self.patch(mock.patch.object(CI, "download_iii", lambda args, folder: (folder / "bin").mkdir(parents=True)))
        self.patch(mock.patch.object(CI.time, "sleep", self.sleep))

    def hand_in(self, files=VECTOR):
        for name, data in files.items():
            (self.out / name).write_bytes(data)
        (self.out / "ready").touch()

    def sleep(self, _):
        self.assertTrue((self.result / "grader.json").exists())
        self.assertEqual((self.result / ".reserve").stat().st_size, CI.RESERVE)  # room for the result
        self.held = open(self.result / ".reserve", "rb")  # a process of the group that holds it open
        self.addCleanup(self.held.close)
        self.sleeps += 1
        if self.sleeps > 1:
            self.fail("still waiting after the hand-in")
        self.deliver()

    def run_command(self, command, **options):
        command = list(map(str, command))
        self.commands.append((command, options))
        if command[:2] == ["docker", "run"]:
            out = Path(next(m for m in command if m.endswith("dst=/lookout/out")).split("src=")[1].split(",")[0])
            answer = self.preflight if "--preflight" in command else self.graded
            if isinstance(answer, Exception):
                raise answer
            if answer is not None:
                (out / ("preflight.json" if "--preflight" in command else "result.json")).write_text(json.dumps(answer))
        return subprocess.CompletedProcess(command, 0, "", "")

    def watch(self, *more):
        with contextlib.redirect_stderr(io.StringIO()):
            return CI.main(["watch", "--out", str(self.out), "--result", str(self.result), "--store",
                            str(self.tmp / "store"), "--work", str(self.work), "--repo", str(ROOT), "--image", "img:1",
                            "--iii-version", "1.2.3", *more])

    def runs(self):
        return [command for command, _ in self.commands if command[:2] == ["docker", "run"]]

    def read(self):
        self.assertEqual(sorted(os.listdir(self.result)), ["grader.json", "result.json"])
        got = json.loads((self.result / "result.json").read_text())
        self.assertEqual(set(got), FIELDS | {"snapshot_sha256"})
        self.assertEqual(set(got["grader"]), {"seconds", "error"})
        return got

    def test_the_first_delivery_is_graded_once(self):
        self.graded["surplus"] = "text"
        self.assertEqual(self.watch(), 0)
        self.assertEqual(json.loads((self.result / "grader.json").read_text()),
                         {"schema": 1, "level": "C2", "store": PIN, "grader": 2, "seed": SEED})
        got = self.read()
        self.assertEqual((got["stage"], got["built"], got["snapshot_sha256"]), ("graded", 0.5, VECTOR_SHA256))
        self.assertEqual(json.loads((self.work / "summary.txt").read_text()), got)
        self.assertEqual(os.fstat(self.held.fileno()).st_size, 0)  # its room is free, though held open
        self.hand_in({"trial.json": b"{}"})  # a second one: the watcher is gone
        self.assertEqual((len(self.runs()), self.sleeps), (2, 1))

    def test_the_level_names_the_pin_the_seed_and_the_count(self):
        for more, level, pin, seed, of, rules in ((), "C2", PIN, SEED, 11, "C2"), \
                (("--level", ""), "C2", PIN, SEED, 11, "C2"), (("--level", "C2"), "C2", PIN, SEED, 11, "C2"), \
                (("--level", "L4"), "L4", L4_PIN, L4_SEED, 28, "L4"), \
                (("--level", "R2"), "R2", PIN, R2_SEED, 11, "C2"), \
                (("--level", "U2"), "U2", U2_PIN, U2_SEED, 11, "C2"), \
                (("--level", "U4"), "U4", L4_PIN, U4_SEED, 28, "L4"):
            with self.subTest(more):
                for folder in (self.out, self.work, self.result):
                    shutil.rmtree(folder, ignore_errors=True)
                self.out.mkdir()
                self.result.mkdir()
                self.commands, self.sleeps = [], 0
                self.preflight = {"commit": pin, "error": None}
                self.graded = None  # no result, so the count is the watcher's own
                self.assertEqual(self.watch(*more), 0)
                self.assertEqual(json.loads((self.result / "grader.json").read_text()),
                                 {"schema": 1, "level": level, "store": pin, "grader": 2, "seed": seed})
                got = self.read()
                self.assertEqual((got["level"], got["functions"]["of"]), (level, of))
                self.assertEqual([command[command.index("--level") + 1] for command in self.runs()], [rules] * 2)

    def test_a_result_names_the_level_of_the_run_and_not_the_one_whose_rules_grade_it(self):
        self.assertEqual(self.watch("--level", "R2"), 0)  # the container answers for C2
        got = self.read()
        self.assertEqual((got["level"], got["stage"], got["built"]), ("R2", "graded", 0.5))

    def test_a_store_of_another_level_or_an_unknown_level_writes_no_grader(self):
        for level, commit, why in (("L4", PIN, L4_PIN), ("", L4_PIN, PIN), ("l4", L4_PIN, "none of C2, L4, R2, U2, U4"),
                                   ("L3", PIN, "none of C2, L4, R2, U2, U4"),
                                   ("U2", PIN, U2_PIN), ("C2", U2_PIN, PIN), ("U4", PIN, L4_PIN)):
            with self.subTest(level):
                shutil.rmtree(self.work, ignore_errors=True)
                self.preflight = {"commit": commit, "error": None}
                self.assertEqual(self.watch("--level", level), 1)
                self.assertEqual(os.listdir(self.result), [])
                self.assertIn(why, (self.work / "summary.txt").read_text())

    def test_the_container(self):
        self.watch("--uid", "1234", "--limit-minutes", "7")
        first, second = self.runs()
        for command in (first, second):
            line = " ".join(command)
            for part in ("--rm --init --name harness-e2e-lookout-grade", "--label harness-e2e.execution=k1",
                         "--label harness-e2e.group=case-lookout-build", "--user 0:0",
                         "--security-opt no-new-privileges", "--network harness-e2e-lookout-grade", "--pids-limit ",
                         "--memory ", "--cpus ", "--workdir / ",
                         "img:1 /usr/bin/python3 -I /lookout/rig/lk_ci.py grade", "--uid 1234"):
                self.assertIn(part, line)
            self.assertNotIn("--privileged", command)
            mounts = {m.split("dst=")[1].split(",")[0]: m for m in command if m.startswith("type=bind")}
            self.assertEqual({name for name, m in mounts.items() if not m.endswith(",readonly")}, {"/lookout/out"})
            self.assertIn(f"src={ROOT}/scripts/lookout,", mounts["/lookout/rig"])
            self.assertIn(f"src={self.tmp}/store,", mounts["/lookout/store"])
            self.assertIn("/lookout/iii", mounts)
            self.assertEqual("/lookout/snapshot" in mounts, command is second)
        limits = [options.get("timeout") for command, options in self.commands if command[:2] == ["docker", "run"]]
        self.assertEqual(limits[1], 7 * 60)
        order = [" ".join(command[1:3]) for command, _ in self.commands]
        self.assertEqual(order, ["network create", "run --rm", "rm -f", "network rm"] * 2)

    def test_a_hostile_out_folder_is_the_deliverys_zero(self):
        secret = self.tmp / "store/rubric.json"
        secret.write_text("the key")

        def replace(name, make):
            def deliver():
                self.hand_in()
                (self.out / name).unlink()
                make(self.out / name)
            return deliver
        cases = {"link": replace("trial.json", lambda path: path.symlink_to(secret)),
                 "pipe": replace("work.tar", os.mkfifo), "folder": replace("stack-t0.yaml", os.mkdir),
                 "large": replace("trial.json", lambda path: path.write_bytes(b" " * ((1 << 20) + 1))),
                 "absent": replace("work.tar", lambda path: None)}
        for name, self.deliver in cases.items():
            with self.subTest(name):
                for folder in (self.out, self.work, self.result):
                    shutil.rmtree(folder, ignore_errors=True)
                self.out.mkdir()
                self.result.mkdir()
                self.commands, self.sleeps = [], 0
                self.assertEqual(self.watch(), 0)
                self.assertEqual(self.read(), {**CI.blank("C2", 11), "stage": "snapshot", "snapshot_sha256": ""})
                self.assertEqual(len(self.runs()), 1)  # the preflight

    def test_a_link_in_place_of_the_out_folder_is_not_followed(self):
        self.hand_in()
        self.out.rename(self.tmp / "elsewhere")
        self.out.symlink_to(self.tmp / "elsewhere")

        def deliver():
            self.out.unlink()
            self.out.mkdir()
            self.hand_in()
        self.deliver = deliver
        self.watch()
        self.assertEqual(self.sleeps, 1)

    def test_a_grading_past_its_limit(self):
        self.graded = subprocess.TimeoutExpired("docker", 1)
        self.assertEqual(self.watch(), 0)
        got = self.read()
        self.assertEqual((got["grader"]["error"], got["built"], got["snapshot_sha256"]), ("timeout", 0, VECTOR_SHA256))
        self.assertEqual([command[1:] for command, _ in self.commands[-2:]],
                         [["rm", "-f", CI.NAME], ["network", "rm", CI.NAME]])

    def test_a_grading_that_leaves_no_result(self):
        self.graded = None
        self.assertEqual(self.watch(), 0)
        self.assertEqual(self.read()["grader"]["error"], "failed")

    def test_a_failed_preflight_writes_no_grader(self):
        for answer in ({"commit": "f" * 40, "error": None}, {"commit": PIN, "error": "the store is open"}, None,
                       subprocess.TimeoutExpired("docker", 1)):
            with self.subTest(answer):
                shutil.rmtree(self.work, ignore_errors=True)
                self.preflight = answer
                self.assertEqual(self.watch(), 1)
                self.assertEqual(os.listdir(self.result), [])
                self.assertIn("preflight", (self.work / "summary.txt").read_text())


class Release(Case):
    def test_the_release_is_the_contracts_or_the_named_one(self):
        cli = {"version": "1.2.3", "target": "t", "asset": "iii-t.tar.gz", "sha256": "sha256:" + "a" * 64}
        contract = self.tmp / "stack-lock.json"
        contract.write_text(json.dumps({"runtime": {"cli": cli}}))
        fetched = []

        def download(url, sha256, destination):
            fetched.append((url, sha256))
            destination.parent.mkdir(parents=True, exist_ok=True)
            with tarfile.open(destination, "w:gz") as tar:
                member = tarfile.TarInfo("iii")
                member.mode = 0o755
                tar.addfile(member)
            return destination
        import prepare_execution
        url = "https://github.com/iii-hq/iii/releases/download/iii/v1.2.3/iii-t.tar.gz"
        with mock.patch.object(prepare_execution, "download", download), \
                mock.patch.object(prepare_execution, "cli_release", return_value=cli) as release:
            for n, (path, tag) in enumerate(((contract, None), (None, "iii/v1.2.3"))):
                CI.download_iii(mock.Mock(contract=path, iii_version=tag), self.tmp / f"iii-{n}")
                self.assertTrue(os.access(self.tmp / f"iii-{n}/bin/iii", os.X_OK))
                self.assertEqual(fetched.pop(), (url, cli["sha256"]))
        release.assert_called_once_with("1.2.3", None)


class Grade(Case):
    """The command that runs in the container, with the grading itself a fake."""

    def setUp(self):
        super().setUp()
        self.out, self.store = self.tmp / "out", self.tmp / "store"
        self.out.mkdir()
        (self.store / "cases/hidden").mkdir(parents=True)
        shutil.copy(SAMPLE, self.store / "rubric.json")
        self.passwd = self.tmp / "passwd"
        self.passwd.touch()
        self.passwd.chmod(0o666)
        self.patch(mock.patch.object(CI, "PASSWD", str(self.passwd)))
        self.chown = self.patch(mock.patch.object(CI.os, "chown"))
        self.patch(mock.patch.object(lk_private, "PRIVATE", str(self.store)))
        self.level = lk_private.level("C2")
        for area in self.level["areas"]:
            (self.store / f"cases/hidden/{area}.json").write_text('[{"id": "a"}]')
        cwd = os.getcwd()
        self.addCleanup(os.chdir, cwd)
        os.chdir("/")

    def grade(self, *more):
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            CI.main(["grade", "--level", "C2", "--store", str(self.store), "--iii", "/opt/iii", "--out", str(self.out),
                     "--uid", "4242", *more])
        self.printed = out.getvalue()

    def result(self):
        got = json.loads((self.out / "result.json").read_text())
        self.assertEqual(set(got), FIELDS)
        return got

    def test_a_graded_delivery(self):
        level, seen = self.level, {}
        grade = {"level": "C2", "stage": "graded", "registered": {name: "one" for name in level["functions"]},
                 "containers": {"one": {"ready_code": "READY", "lang_files": []}}, "workers": {}, "lib_pass": {},
                 "areas": dict.fromkeys(level["areas"], 0.9), "refused": 2, "breaches": ["text of the delivery"],
                 "stops": {}, "probed": {}, "error": "text of the delivery"}

        def fake(*args, **options):
            seen.update(args=args, options=options, env=dict(os.environ))
            return grade
        os.environ["PATH"] = image = os.environ["PATH"] + ":/image/bin"
        with mock.patch.object(lk_grade, "grade", fake):
            self.grade("--snapshot", "/in", "--deadline", "50", "--wait", "20")
        got = self.result()
        self.assertEqual(seen["args"], ("/in", "work", f"{self.out}/grade", "C2"))
        self.assertEqual(seen["options"], {"deadline_s": 50, "wait_s": 20})
        env = seen["env"]
        self.assertEqual({name: env[name] for name in ("PATH", "HOME", "LOOKOUT_ISOLATION", "LOOKOUT_DELIVERY_PATH",
                                                       "LOOKOUT_PRIVATE")},
                         {"PATH": "/opt/iii:/usr/sbin:/usr/bin:/sbin:/bin", "HOME": "/root",
                          "LOOKOUT_ISOLATION": "user:4242", "LOOKOUT_DELIVERY_PATH": image,
                          "LOOKOUT_PRIVATE": str(self.store)})
        self.assertEqual(self.passwd.stat().st_mode & 0o777, 0o644)
        self.assertEqual(self.out.stat().st_mode & 0o777, 0o711)
        n = len(level["functions"])
        self.assertEqual((got["stage"], got["functions"], got["areas"], got["built"], got["breaches"], got["pass"]),
                         ("graded", {"registered": n, "of": n}, grade["areas"], 0.9, 2, False))
        self.assertEqual(got["fail"], lk_score.milestones(grade, lk_score.score(grade, lk_private.rubric()))["fail"])
        self.assertIsNone(got["grader"]["error"])
        self.assertIsNone(got["edge"])
        self.assertNotIn("delivery", json.dumps(got) + self.printed)
        edge = {"classes": 3, "failed": ["k2"]}
        grade.update(edge=edge, areas={**grade["areas"], "edge": 0.5})
        with mock.patch.object(lk_grade, "grade", fake):
            self.grade("--snapshot", "/in")
        got = self.result()
        self.assertEqual((len(level["areas"]), got["edge"], got["built"]), (3, edge, 0.8))
        self.assertIn("area:edge", got["fail"])

    def test_a_grader_that_fails_still_writes_a_result(self):
        with mock.patch.object(lk_grade, "grade", side_effect=RuntimeError("text of the delivery")):
            self.grade("--snapshot", "/in")
        got = self.result()
        self.assertEqual((got["grader"]["error"], got["built"], got["areas"], got["edge"], got["pass"]),
                         ("failed", 0, {}, None, False))
        self.assertNotIn("delivery", json.dumps(got) + self.printed)
        self.assertIn("RuntimeError", self.printed)

    def test_a_working_folder_the_delivery_can_write_is_refused(self):
        open_folder = self.tmp / "open"
        open_folder.mkdir()
        open_folder.chmod(0o777)
        os.chdir(open_folder)
        with mock.patch.object(lk_grade, "grade") as grade:
            self.grade("--snapshot", "/in")
        grade.assert_not_called()
        self.assertEqual(self.result()["grader"]["error"], "failed")

    def preflight(self, can=("-r /",), states=("ready",)):
        def run(command, **_):
            if command[0] == "git":
                self.assertEqual(command, ["git", "-C", str(self.store), "rev-parse", "HEAD"])
                return subprocess.CompletedProcess(command, 0, "c0ffee\n", "")
            self.assertEqual(command[:-2], [*lk_stack.wall("/"), "/usr/bin/test"])
            return subprocess.CompletedProcess(command, int(" ".join(command[-2:]) not in can))

        @contextlib.contextmanager
        def started(collector, compose, run, containers, functions):
            self.containers = containers
            yield 47100, {}, [{"container": "state", "state": state} for state in states]
        with mock.patch.object(CI, "_run", run), mock.patch.object(lk_grade, "_started", started), \
                mock.patch.object(lk_stack, "make_trial", os.makedirs), \
                mock.patch.object(lk_stack, "env_map", return_value={}):
            self.grade("--preflight")
        return json.loads((self.out / "preflight.json").read_text())

    def test_the_preflight_reports_the_stores_commit(self):
        self.assertEqual(self.preflight(), {"commit": "c0ffee", "error": None})
        self.assertEqual(set(self.containers), set(lk_grade.packages()))
        self.assertFalse((self.out / "result.json").exists())

    def test_the_preflight_refuses(self):
        for name, options in {"open store": {"can": ("-r /", f"-r {self.store}/rubric.json")},
                              "open listing": {"can": ("-r /", f"-r {self.out}")},
                              "no other user": {"can": ()}, "a package down": {"states": ("ready", "failed")},
                              "writable tools": {"can": ("-r /", "-w /usr/bin")}}.items():
            with self.subTest(name):
                shutil.rmtree(self.out)
                self.out.mkdir()
                self.assertTrue(self.preflight(**options)["error"])

    def test_the_preflight_needs_the_levels_cases(self):
        (self.store / f"cases/hidden/{self.level['areas'][0]}.json").unlink()
        self.assertTrue(self.preflight()["error"])

    def test_the_preflight_refuses_a_bad_edge_file_with_no_word_of_it(self):
        rubric = json.loads(SAMPLE.read_text())
        rubric["levels"]["C2"]["edge"] = True
        (self.store / "rubric.json").write_text(json.dumps(rubric))
        for n, area in enumerate(self.level["areas"]):
            (self.store / f"cases/hidden/{area}.json").write_text(json.dumps([{"id": f"a{n}"}]))
        good = [{"id": "c1"}, {"id": "e1", "class": "k1", "control": "c1"}]
        for rows, error in ((good, None), ([], "no case has a class"), (good[:1], "no case has a class"),
                            (good[1:], "the control of a case"),
                            ([*good, {**good[1], "id": "e2", "class": 2}], "the class of a case"),
                            ([*good, {**good[1], "id": "e2", "class": "made-up words"}], "the class of a case"),
                            ([*good, {"id": "a0"}], "two cases of the grade")):
            with self.subTest(error):
                (self.store / "cases/hidden/edge.json").write_text(json.dumps(rows))
                shutil.rmtree(self.out)
                self.out.mkdir()
                got = self.preflight()["error"]
                self.assertEqual(got is None, error is None, got)
                self.assertIn(error or "", got or "")
                self.assertNotRegex(got or "", r"\b[acek]\d\b|\b2\b|made-up|words")


class ExportStore(Case):
    """An invented store: three domains, two levels, and a reference with a worker per domain."""
    DOMAINS = {"oak": ["knot", "leaf"], "elm": ["twig"], "yew": ["bark", "root"]}

    def setUp(self):
        super().setUp()
        self.store, self.slice = self.tmp / "store", self.tmp / "slice"
        contract = self.tmp / "functions.json"
        contract.write_text(json.dumps({f"lookout::{f}": {} for names in self.DOMAINS.values() for f in names}))
        domains = {name: {"functions": [f"lookout::{f}" for f in names], "lib_functions": [], "areas": [f"{name}_area"],
                          "scored": False, "accepted": [{"runtime": f"{name}-run", "dependency": f"zz-{name}"}],
                          "probe": []} for name, names in self.DOMAINS.items()}
        rubric = {"versions": {f"zz-{name}": "1" for name in domains}, "searches": ["yew"], "domains": domains,
                  "levels": {"C2": {"name": "two", "domains": ["oak", "elm"], "limit_min": 9},
                             "L4": {"name": "all", "domains": list(domains), "limit_min": 99}}}
        (self.store / "cases/hidden").mkdir(parents=True)
        (self.store / "rubric.json").write_text(json.dumps(rubric))
        (self.store / "CANARY").write_text("canary")
        (self.store / "cases/public-index.json").write_text('{"p001": "yew_area"}')
        for name, names in self.DOMAINS.items():
            (self.store / f"cases/hidden/{name}_area.json").write_text(json.dumps(
                [{"id": f"{name}-1", "lib": False, "steps": [{"function": f"lookout::{names[0]}"}]}]))
        self.sources = {name: " ".join(names) for name, names in self.DOMAINS.items()}
        self.patch(mock.patch.multiple(lk_private, PRIVATE=str(self.store), CONTRACT=contract))

    def reference(self):
        containers = {f"w-{name}": {"worker": f"path://./{name}", "restart": "no",
                                    "start_after": ["state", "w-yew", "w-oak"]} for name in self.DOMAINS}
        containers["state"] = {"worker": "package://state"}
        files = {"worker-compose.yaml": json.dumps({"containers": containers}),
                 "NOTES": "yew", **{f"{name}/src/main.x": text for name, text in self.sources.items()}}
        with tarfile.open(self.store / "reference.tar", "w") as tar:
            for name, text in files.items():
                member = tarfile.TarInfo(f"./{name}")
                member.size = len(text)
                tar.addfile(member, io.BytesIO(text.encode()))

    def export(self, *more):
        with contextlib.redirect_stdout(io.StringIO()):
            return CI.main(["export-store", "--level", "C2", *more, str(self.slice)])

    def names(self):
        return sorted(p.relative_to(self.slice).as_posix() for p in self.slice.rglob("*") if p.is_file())

    def test_the_slice_names_nothing_of_the_other_domain(self):
        self.reference()
        self.export("--control")
        self.assertEqual(self.names(), ["cases/hidden/elm_area.json", "cases/hidden/oak_area.json",
                                        "cases/public-index.json", "reference.tar", "rubric.json"])
        for path in filter(Path.is_file, self.slice.rglob("*")):
            for word in (b"yew", b"bark", b"root\"", b"lookout::root", b"L4", b"canary"):
                self.assertNotIn(word, path.read_bytes(), path)
        with tarfile.open(self.slice / "reference.tar") as tar:
            self.assertEqual(tar.getnames(), ["worker-compose.yaml", "oak/src/main.x", "elm/src/main.x"])
            containers = json.load(tar.extractfile("worker-compose.yaml"))["containers"]
        self.assertEqual({key: row.get("start_after") for key, row in containers.items()},
                         {"w-oak": ["state", "w-oak"], "w-elm": ["state", "w-oak"], "state": None})

    def test_the_grader_reads_the_slice(self):
        self.export()
        self.assertNotIn("reference.tar", self.names())
        with tarfile.open(self.tmp / "work.tar", "w"):
            pass
        with mock.patch.object(lk_private, "PRIVATE", str(self.slice)), \
                mock.patch.multiple(lk_stack, make_trial=os.makedirs, env_map=lambda trial: {}), \
                mock.patch.object(lk_grade, "CACHE", str(self.tmp / "none")):
            got = lk_grade.grade(str(self.tmp / "work.tar"), "work", str(self.tmp / "graded"), "C2")
        self.assertEqual((got["areas"], got["cases"]), ({"oak_area": 0, "elm_area": 0}, {"oak-1": 0, "elm-1": 0}))

    def test_the_slice_of_the_whole_product_has_no_public_case_to_grade(self):
        with contextlib.redirect_stdout(io.StringIO()):
            CI.main(["export-store", "--level", "L4", str(self.slice)])
        with mock.patch.object(lk_private, "PRIVATE", str(self.slice)):
            self.assertEqual(lk_grade.read_public(lk_private.level("L4")), {})
        (self.slice / "cases/public-index.json").unlink()  # a store without the index is still refused
        with mock.patch.object(lk_private, "PRIVATE", str(self.slice)), self.assertRaises(FileNotFoundError):
            lk_grade.read_public(lk_private.level("L4"))

    def test_a_slice_with_the_area_edge_is_made_from_the_slice_without_it(self):
        self.export()
        plain, whole = self.slice, self.tmp / "slice-u2"
        rubric = json.loads((plain / "rubric.json").read_text())
        self.assertNotIn("edge", rubric["levels"]["C2"])
        rubric["levels"]["C2"]["edge"] = True
        (plain / "rubric.json").write_text(json.dumps(rubric))
        cases = [{"id": "c1", "lib": False, "steps": [{"function": "lookout::twig"}]},
                 {"id": "e1", "lib": False, "class": "k1", "control": "c1", "steps": [{"function": "lookout::twig"}]}]
        (plain / "cases/hidden/edge.json").write_text(json.dumps(cases))
        self.slice = whole
        with mock.patch.object(lk_private, "PRIVATE", str(plain)):
            self.export()
            self.assertEqual(self.names(), ["cases/hidden/edge.json", "cases/hidden/elm_area.json",
                                            "cases/hidden/oak_area.json", "cases/public-index.json", "rubric.json"])
            self.assertEqual(json.loads((whole / "rubric.json").read_text()), rubric)
            self.assertEqual(json.loads((whole / "cases/hidden/edge.json").read_text()), cases)
            # The look-through of the command covers the file too.
            cases[0]["steps"][0]["function"] = "lookout::bark"
            (plain / "cases/hidden/edge.json").write_text(json.dumps(cases))
            self.slice = self.tmp / "refused"
            with self.assertRaises(ValueError):
                self.export()

    def test_a_reference_it_cannot_cut_is_refused(self):
        self.sources["elm"] = "knot leaf twig"  # two workers name all of oak's functions
        self.reference()
        with self.assertRaises(ValueError):
            self.export("--control")

    def test_a_worker_of_the_level_may_call_another_domain(self):
        self.sources["elm"] = "twig lookout::bark"
        self.reference()
        self.export("--control")
        with tarfile.open(self.slice / "reference.tar") as tar:
            self.assertEqual(tar.extractfile("elm/src/main.x").read(), b"twig lookout::bark")

    def test_a_case_of_another_domain_is_refused(self):
        (self.store / "cases/hidden/elm_area.json").write_text('[{"id": "x", "steps": [{"function": "lookout::bark"}]}]')
        with self.assertRaises(ValueError):
            self.export()

    def test_the_folder_must_be_fresh(self):
        self.slice.mkdir()
        (self.slice / "old").touch()
        with self.assertRaises(FileExistsError):
            self.export()


if __name__ == "__main__":
    unittest.main()
