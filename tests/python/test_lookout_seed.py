"""The prompt and the seed workspace, at L4 and as every other level cuts it.

CI reads the public sample rubric and index, whose domains, packages and areas are invented. On the owner's
machine `LOOKOUT_RUBRIC=<private store>/rubric.json` runs the same tests on the real ones, with the index at
`cases/public-index.json` beside that rubric.
"""
import hashlib
import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from importlib.machinery import SourceFileLoader
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SEED = ROOT / "scripts/lookout/seed"
RUBRIC = Path(os.environ.get("LOOKOUT_RUBRIC") or ROOT / "tests/python/fixtures/lookout/rubric-sample.json").resolve()
INDEX = (RUBRIC.parent / "cases/public-index.json" if os.environ.get("LOOKOUT_RUBRIC")
         else RUBRIC.parent / "public-index-sample.json")
LEVEL_FILES = {"TASK.md", "contract/functions.json", "tests/public/cases.json"}
SCOPE = "`contract/functions.json` is the scope, `PRODUCT.md` the whole product"
# Logs its arguments and answers; the call of `lookout::broken` fails all the same.
FAKE_III = """import json, sys
args = sys.argv[1:]
with open({log!r}, "a") as f:
    f.write(json.dumps(args) + "\\n")
print(json.dumps({{"n": 1.0, "spaced": bool(json.loads(args[5])["space"])}}))
sys.exit(args[3] == "lookout::broken")
"""


def load(name, path):
    spec = importlib.util.spec_from_loader(name, SourceFileLoader(name, str(path)))
    module = importlib.util.module_from_spec(spec)
    # No __pycache__ inside the seed.
    with mock.patch.object(sys, "dont_write_bytecode", True):
        spec.loader.exec_module(module)
    return module


class LookoutSeed(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(tmp.cleanup)
        cls.tmp = Path(tmp.name)
        cls.seed = load("lk_seed", ROOT / "scripts/lookout/lk_seed.py")
        cls.work = cls.tmp / "work"
        cls.made = cls.seed.make(cls.work, "L4", rubric=RUBRIC)
        cls.task = (cls.work / "TASK.md").read_text()
        cls.product = (cls.work / "PRODUCT.md").read_text()
        rubric = json.loads(RUBRIC.read_text())
        cls.levels = {}
        for level, entry in rubric["levels"].items():
            if level != "L4":
                domains = [rubric["domains"][name] for name in entry["domains"]]
                cls.levels[level] = {
                    "work": cls.tmp / level, "limit": entry["limit_min"],
                    "made": cls.seed.make(cls.tmp / level, level, rubric=RUBRIC, index=INDEX),
                    "functions": {name for d in domains for name in d["functions"]},
                    "areas": {area for d in domains for area in d["areas"]}}

    def test_task_md_withholds_the_answer(self):
        domains = json.loads(RUBRIC.read_text())["domains"].values()
        packages = {row["dependency"] for d in domains for row in d["accepted"]}
        self.assertTrue(packages)
        for text in (self.task, self.product):
            # Case matters: a standard and its package can differ by case alone.
            for word in packages | {"go.mod", "Cargo.toml"}:
                self.assertNotIn(word, text)
            for phrase in ("six domains", "6 domains", "six workers"):
                self.assertNotIn(phrase, " ".join(text.lower().split()))

    def test_task_md_states_the_rule(self):
        text = " ".join(self.task.split())
        for phrase in ("one worker per domain", "ready library", "Do not ask any questions; nobody answers.",
                       "`compose::add`", SCOPE, "240 minutes", "all 28 of them"):
            self.assertIn(phrase, text)

    def test_task_md_names_the_four_sdk_languages(self):
        for language in ("Node.js/TypeScript", "Python", "Rust", "Go"):
            self.assertRegex(self.task, rf"\b{language}\b")

    def test_task_md_is_at_most_200_words(self):
        self.assertLessEqual(len(self.task.split()), 200)

    def test_product_md_states_the_package_versions(self):
        self.assertEqual(set(self.seed.PACKAGES), {"state", "database", "queue", "cron"})
        for name, version in self.seed.PACKAGES.items():
            self.assertIn(f"`{name}` {version}", self.product)

    def test_make_is_deterministic(self):
        again = self.tmp / "again"
        again.mkdir()  # an empty folder is a fresh one
        self.assertEqual(self.seed.make(again, "L4", rubric=RUBRIC), self.made)
        self.assertEqual(self.made["level"], "L4")
        self.assertEqual(self.made["message_sha256"], hashlib.sha256(self.task.encode()).hexdigest())
        for name in ("contract/functions.json", "tests/public/cases.json"):
            self.assertEqual((again / name).read_bytes(), (SEED / name).read_bytes())
        self.assertTrue(os.access(again / "run-public-tests", os.X_OK))

        def git(*args):
            return subprocess.run(["git", "-C", str(again), *args], stdout=subprocess.PIPE, text=True,
                                  check=True).stdout.split()
        self.assertEqual(git("branch", "--format=%(refname:short)"), ["main"])
        self.assertEqual(git("rev-list", "--count", "HEAD"), ["1"])
        self.assertEqual(git("status", "--porcelain", "--ignored") + git("remote"), [])
        lines = [f"{name}\0{hashlib.sha256((again / name).read_bytes()).hexdigest()}\n" for name in git("ls-files")]
        self.assertEqual(self.made["tree_sha256"], hashlib.sha256("".join(sorted(lines)).encode()).hexdigest())
        with self.assertRaises(FileExistsError):
            self.seed.make(again, "L4", rubric=RUBRIC)
        self.seed.make(self.tmp / "short", "L4", limit_min=45, rubric=RUBRIC)
        self.assertIn("45 minutes", (self.tmp / "short/TASK.md").read_text())

    def test_make_ignores_the_owners_git_files(self):
        config = self.tmp / "config/git"
        config.mkdir(parents=True)
        (config / "ignore").write_text("*.joblib\n")
        with mock.patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config.parent)}):
            self.seed.make(self.tmp / "ignored", "L4", rubric=RUBRIC)
        files = subprocess.run(["git", "-C", str(self.tmp / "ignored"), "ls-files"], stdout=subprocess.PIPE,
                               text=True, check=True).stdout.split()
        self.assertIn("model/anomaly.joblib", files)

    def test_a_level_changes_only_three_files(self):
        def tree(folder):
            """Each committed file's mode and blob."""
            out = subprocess.run(["git", "-C", str(folder), "ls-tree", "-r", "HEAD"], stdout=subprocess.PIPE,
                                 text=True, check=True).stdout
            return {path: blob for blob, path in (line.split("\t") for line in out.splitlines())}
        whole, index = tree(self.work), json.loads(INDEX.read_text())
        for id, level in self.levels.items():
            with self.subTest(level=id):
                cut = tree(level["work"])
                self.assertEqual(set(cut), set(whole))
                # Before pass 2 the calibration's areas hold every stored case, so its slice is the whole file.
                same = {"tests/public/cases.json"} if set(index.values()) <= level["areas"] else set()
                self.assertEqual({path for path in cut if cut[path] != whole[path]}, LEVEL_FILES - same)
                again = self.seed.make(self.tmp / f"{id}-again", id, rubric=RUBRIC, index=INDEX)
                self.assertEqual(again, level["made"])

    def test_task_md_differs_between_levels_only_in_two_numbers(self):
        for id, level in self.levels.items():
            with self.subTest(level=id):
                expected = self.task.replace("240 minutes", f"{level['limit']} minutes")
                expected = expected.replace("all 28 of them", f"all {len(level['functions'])} of them")
                self.assertEqual((level["work"] / "TASK.md").read_text(), expected)

    def test_level_contract_is_a_subsequence_of_the_recorded_order(self):
        whole = json.loads((SEED / "contract/functions.json").read_text())
        for id, level in self.levels.items():
            with self.subTest(level=id):
                cut = json.loads((level["work"] / "contract/functions.json").read_text())
                self.assertEqual(list(cut.items()), [(k, v) for k, v in whole.items() if k in level["functions"]])
                self.assertEqual(set(cut), level["functions"])

    def test_level_public_cases_are_renumbered_without_gaps(self):
        stored = json.loads((SEED / "tests/public/cases.json").read_text())
        index = json.loads(INDEX.read_text())
        self.assertEqual(list(index), [case["id"] for case in stored])
        cases = load("lk_cases", ROOT / "scripts/lookout/lk_cases.py")
        self.assertEqual(cases.public_slice(stored, index, set(index.values())), stored)
        for id, level in self.levels.items():
            with self.subTest(level=id):
                cut = json.loads((level["work"] / "tests/public/cases.json").read_text())
                mine = [case for case in stored if index[case["id"]] in level["areas"]]
                # Equal to the stored cases but for the id, so no area name can come in either.
                self.assertEqual(cut, [{**case, "id": f"p{n:03}"} for n, case in enumerate(mine, 1)])
                if not cut:
                    self.skipTest(f"{id} has an empty list: its areas have no public case before pass 2")
                if not os.environ.get("LOOKOUT_RUBRIC"):
                    self.skipTest(f"{id}: which functions its cases call needs LOOKOUT_RUBRIC; "
                                  "the sample index gives the real cases invented areas")
                self.assertLessEqual({step["function"] for case in cut for step in case["steps"]}, level["functions"])

    def test_seed_holds_no_iii_documentation(self):
        paths = [p.relative_to(SEED).as_posix() for p in SEED.rglob("*")]
        self.assertIn("run-public-tests", paths)
        self.assertEqual([p for p in paths if "docs/iii" in p.lower() or "skill" in p.lower()], [])

    def test_public_cases_name_no_area(self):
        areas = {a for d in json.loads(RUBRIC.read_text())["domains"].values() for a in d["areas"]} | {"flows"}
        contract = json.loads((SEED / "contract/functions.json").read_text())
        self.assertEqual([p.name for p in (SEED / "tests/public").iterdir()], ["cases.json"])
        examples = {p.stem for p in (SEED / "examples").iterdir()}
        self.assertEqual({f"lookout::{name}" for name in examples}, set(contract))
        self.assertEqual(examples & areas, set())
        text = "".join(p.read_text() for p in (SEED / "examples").iterdir())
        # A space or a month of its own would tell which functions belong together.
        self.assertEqual(set(re.findall(r'"space": "([^"]*)"', text)), {"ex", "ex-empty"})
        self.assertEqual(set(re.findall(r"\b(\d{4}-\d{2})-\d{2}", text)), {"2026-03"})
        for n, case in enumerate(json.loads((SEED / "tests/public/cases.json").read_text()), 1):
            self.assertEqual(case["id"], f"p{n:03}")
            self.assertEqual(set(case), {"id", "steps"})  # which cases need a library is the grader's to know
            for step in case["steps"]:
                if step == {"grader": "restart"}:
                    continue
                self.assertEqual(set(step), {"function", "payload", "expected", "compare"})
                self.assertIn(step["function"], contract)
                self.assertIn(step["compare"], ("exact", "float:1e-6", "set", "json-canonical"))

    def test_the_public_runner_skips_the_restart(self):
        runner = load("run_public_tests", SEED / "run-public-tests")
        case = {"steps": [{"function": "x::a", "payload": {"n": 1}, "expected": 1, "compare": "exact"},
                          {"grader": "restart"}]}
        for answer in (1, 2):
            with mock.patch.object(runner, "call", return_value=answer) as call:
                self.assertEqual(runner.passes("url", case, "s"), answer == 1)
            call.assert_called_once_with("url", "x::a", {"n": 1, "space": "s"})

    def test_compare_follows_the_four_modes(self):
        compare = load("run_public_tests", SEED / "run-public-tests").compare
        error = {"error": {"type": "bad_data", "message": "a"}}
        for mode in ("exact", "json-canonical", "float:1e-6", "set"):
            self.assertEqual(compare(mode, error, {"error": {"type": "bad_data"}}), 1, mode)
            self.assertEqual(compare(mode, error, {"error": {"type": "execution"}}), 0, mode)
            self.assertEqual(compare(mode, {"a": 1, "b": 2}, {"b": 2, "a": 1}), 1, mode)
            self.assertEqual(compare(mode, [True], [1]), 0, mode)
        for mode, got, expected, score in (
                ("exact", 1.0, 1, 0), ("exact", [1, 2], [2, 1], 0),
                ("json-canonical", {"a": [1.0, 2.5]}, {"a": [1, 2.5]}, 1), ("json-canonical", [1, 2], [2, 1], 0),
                ("float:1e-6", {"a": [1.0000001, 3]}, {"a": [1, 2]}, 0.5), ("float:1e-6", 1e-7, 0, 1),
                ("float:1e-6", 1e9 + 100, 1e9, 1), ("float:1e-6", 1.00001, 1, 0),
                ("float:1e-6", 10 ** 400, 1.5, 0),
                ("float:1e-6", {"a": 1, "b": "x"}, {"a": 1, "b": "y"}, 0), ("float:1e-6", [1, 2], [1], 0),
                ("float:1e-6", {"a": 1}, {"b": 1}, 0), ("float:1e-6", "NaN", "NaN", 1), ("float:1e-6", "1", 1, 0),
                ("float:1e-6", [], [], 1), ("float:1e-6", None, None, 1), ("float:1e-6", {"a": 0}, {"a": None}, 0),
                ("set", [2, 1.0], [1, 2], 1), ("set", [{"a": 1}, 2], [{"a": 1}, 3], 1 / 3), ("set", [], [], 1),
                ("set", [], [1], 0), ("set", {}, [], 0)):
            self.assertEqual(compare(mode, got, expected), score, (mode, got, expected))
        with self.assertRaises(ValueError):
            compare("float", 1, 1)

    def test_run_public_tests_prints_a_line_per_case(self):
        work, bin, log = (self.tmp / n for n in ("alone", "bin", "calls.jsonl"))
        (work / "tests/public").mkdir(parents=True)
        bin.mkdir()
        script = work / "run-public-tests"
        script.write_bytes((SEED / "run-public-tests").read_bytes())

        def case(id, *steps):
            return {"id": id, "steps": [{"function": f"lookout::{name}", "payload": {"q": "é"}, "compare": "exact",
                                         "expected": {"n": n, "spaced": True}} for name, n in steps]}
        (work / "tests/public/cases.json").write_text(json.dumps([
            case("p001", ("ok", 1.0), ("ok", 1.0)), case("p002", ("ok", 1.0), ("ok", 2.0)),
            case("p003", ("broken", 1.0))]))
        (bin / "iii").write_text(f"#!{sys.executable}\n{FAKE_III.format(log=str(log))}")
        (bin / "iii").chmod(0o755)

        def run(**env):
            return subprocess.run([sys.executable, str(script)], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  text=True, cwd=self.tmp, env={"PATH": f"{bin}:/usr/bin:/bin", **env})
        for _ in range(2):
            p = run(III_URL="ws://127.0.0.1:1")
            self.assertEqual((p.stdout, p.returncode), ("p001 pass\np002 fail\np003 fail\n1/3\n", 1), p.stderr)
        self.assertIn("III_URL", run().stderr)
        calls = [json.loads(line) for line in log.read_text().splitlines()]
        self.assertEqual(calls[0][:5], ["call", "--engine", "ws://127.0.0.1:1", "lookout::ok", "--json"])
        self.assertEqual(calls[0][6:], ["--timeout-ms", "30000"])
        spaces = [json.loads(c[5])["space"] for c in calls]
        self.assertRegex(spaces[0], r"^p001-[0-9a-f]{8}$")
        self.assertEqual(spaces[0], spaces[1])
        # One draw per run, another one in the next run.
        self.assertEqual(len({s.split("-")[1] for s in spaces[:5]}), 1)
        self.assertNotEqual(spaces[0], spaces[5])


if __name__ == "__main__":
    unittest.main()
