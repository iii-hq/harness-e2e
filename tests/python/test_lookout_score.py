import contextlib
import copy
import importlib.util
import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SAMPLE = ROOT / "tests/python/fixtures/lookout/rubric-sample.json"
RUBRIC = json.loads(SAMPLE.read_text())
# A level of two domains of the test's own: cobalt has two areas and a Go row, birch one and rows of two runtimes.
RUBRIC["levels"]["T2"] = {"name": "two", "domains": ["cobalt", "birch"], "limit_min": 90}
LIB = {"cobalt": "example.invalid/zz-sample-cobalt", "birch": "zz-sample-birch-py"}


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/lookout/{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


SCORE = load("lk_score")


def facts(level="T2", owners=None, **changes):
    """The `grade.json` of the reference: one container per domain, each in its runtime and with its library."""
    owners = owners or {"cobalt": "metal", "birch": "wood"}
    names = sorted(set(owners.values()))
    grade = {"level": level, "stage": "graded",
             "registered": {f: owners[d] for d in owners for f in RUBRIC["domains"][d]["functions"]},
             "containers": {name: {} for name in names},
             "workers": {"metal": {"runtime": "go", "manifests": {"go.mod": f"require {LIB['cobalt']} v1.2.3\n"},
                                   "locks": {}},
                         "wood": {"runtime": "python", "manifests": {"requirements.txt": LIB["birch"]}, "locks": {}}},
             "areas": {"cobalt_one": 1, "cobalt_two": 0.9, "birch": 0.95}, "lib_pass": {"cobalt": 1, "birch": 0.9},
             "stops": {name: {d: owners[d] != name for d in owners} for name in names}}
    return {**grade, **changes}


def score(grade):
    return SCORE.score(grade, RUBRIC)


class LookoutScore(unittest.TestCase):
    def test_reference_facts_score_one_and_one(self):
        grade = facts()
        before = copy.deepcopy(grade)
        self.assertEqual(score(grade), {
            "live": {"cobalt": True, "birch": True}, "owners": {"cobalt": ["metal"], "birch": ["wood"]},
            "partition": [{"worker": "metal", "domains": ["cobalt"]}, {"worker": "wood", "domains": ["birch"]}],
            "split": {"cobalt": 1, "birch": 1}, "language": {"cobalt": 1, "birch": 1}, "flags": [],
            "split_score": 1, "language_score": 1})
        self.assertEqual(grade, before)
        with tempfile.TemporaryDirectory() as tmp, mock.patch.dict(os.environ, LOOKOUT_RUBRIC=f"{tmp}/rubric.json"):
            Path(tmp, "rubric.json").write_text(json.dumps(RUBRIC))
            Path(tmp, "grade.json").write_text(json.dumps(grade))
            with mock.patch.object(sys, "argv", ["lk_score.py", f"{tmp}/grade.json"]), \
                    contextlib.redirect_stdout(io.StringIO()) as out:
                SCORE.main()
            self.assertEqual(out.getvalue(),
                             "behaviour 0.95\nsplit_score 1.0\nlanguage_score 1.0\nflags none\n")
            self.assertEqual(json.loads(Path(tmp, "score.json").read_text()), score(grade))

    def test_a_monolith_scores_zero_split(self):
        got = score(facts(owners={"cobalt": "metal", "birch": "metal"}))
        self.assertEqual((got["split"], got["split_score"]), ({"cobalt": 0, "birch": 0}, 0))
        self.assertEqual(got["partition"], [{"worker": "metal", "domains": ["cobalt", "birch"]}])
        self.assertIn("MERGE:cobalt+birch", got["flags"])
        # The other domain need not be live.
        got = score(facts(owners={"cobalt": "metal", "birch": "metal"},
                          areas={"cobalt_one": 1, "cobalt_two": 1, "birch": 0}))
        self.assertEqual(got["split"], {"cobalt": 0, "birch": 0})
        # One function of another domain is enough.
        grade = facts()
        grade["registered"][RUBRIC["domains"]["birch"]["functions"][0]] = "metal"
        self.assertEqual(score(grade)["split_score"], 0)

    def test_two_stub_workers_score_zero_split(self):
        none = {"cobalt": False, "birch": False}
        got = score(facts(areas={"cobalt_one": 0, "cobalt_two": 0, "birch": 0}, lib_pass={"cobalt": 0, "birch": 0},
                          stops={"metal": none, "wood": none}))
        self.assertEqual((got["live"], got["split_score"], got["language_score"], got["flags"]),
                         ({"cobalt": False, "birch": False}, 0, 0, []))

    def test_a_domain_that_falls_with_another_container_loses_its_split(self):
        stops = facts()["stops"]
        core = {"containers": {"metal": {}, "wood": {}, "core": {}}}
        got = score(facts(**core, stops={**stops, "core": {"cobalt": False, "birch": False}}))
        self.assertEqual((got["split_score"], got["flags"]), (0, []))
        got = score(facts(**core, stops={**stops, "core": {"cobalt": True, "birch": False}}))
        self.assertEqual((got["split"], got["split_score"]), ({"cobalt": 1, "birch": 0}, 0.5))

    def test_two_workers_inside_one_domain_cost_nothing(self):
        grade = facts()
        grade["registered"][RUBRIC["domains"]["cobalt"]["functions"][0]] = "metal-2"
        grade["workers"]["metal-2"] = grade["workers"]["metal"]
        grade["containers"]["metal-2"] = {}
        # Each half of cobalt falls with the other; a container that owns some of it does not count against it.
        grade["stops"]["metal-2"] = {"cobalt": False, "birch": True}
        got = score(grade)
        self.assertEqual((got["owners"]["cobalt"], got["split_score"], got["language_score"], got["flags"]),
                         (["metal-2", "metal"], 1, 1, []))

    def test_right_runtime_without_library_cases_scores_zero_language(self):
        got = score(facts(lib_pass={"cobalt": 0.4, "birch": 0.9}))
        self.assertEqual((got["language"], got["language_score"], got["flags"]), ({"cobalt": 0, "birch": 1}, 0.5, []))

    def test_library_cases_from_an_unlisted_runtime_flag_table_gap(self):
        grade = facts()
        grade["workers"]["wood"]["runtime"] = "go"
        got = score(grade)
        self.assertEqual((got["language"], got["split_score"], got["flags"]),
                         ({"cobalt": 1, "birch": 0}, 1, ["TABLE_GAP:birch"]))
        # Every worker that owns a library-decided function answers for its runtime, and only those.
        for function, value in ((RUBRIC["domains"]["birch"]["lib_functions"][0], 0), ("lookout::set_routing", 1)):
            grade = facts()
            grade["registered"][function] = "metal-2"
            grade["workers"]["metal-2"] = {"runtime": "go", "manifests": {}, "locks": {}}
            self.assertEqual(score(grade)["language"]["birch"], value)

    def named(self, domain, **files):
        """Whether a worker of the domain names its library in these files, given as `go_mod=...`."""
        grade = facts()
        files = {name.replace("_", "."): text for name, text in files.items()}
        worker = "metal" if domain == "cobalt" else "wood"
        kind = "locks" if set(files) & {"go.sum", "uv.lock"} else "manifests"
        grade["workers"][worker].update({"manifests": {}, "locks": {}, kind: files})
        flags = score(grade)["flags"]
        self.assertIn(flags, ([], [f"MANIFEST_MISSING:{worker}"]))
        return not flags

    def test_a_library_is_read_from_a_manifest_or_a_lock(self):
        for text, found in ((f"module x\nrequire {LIB['cobalt']} v1.2.3 // indirect\n", True),
                            (f"require (\n\tother.invalid/a v1.0.0\n\t{LIB['cobalt']} v1.2.3\n)\n", True),
                            (f"require other.invalid/a v1.0.0 // {LIB['cobalt']}\n", False),
                            (f"// require {LIB['cobalt']} v1.2.3\n", False),
                            (f"require {LIB['cobalt']}-extra v1.2.3\nrequire {LIB['cobalt']}/v2 v2.0.0\n", False),
                            (f"module {LIB['cobalt']}\nexclude (\n\t{LIB['cobalt']} v1.2.3\n)\n", False),
                            ("(\n)\n", False)):
            self.assertIs(self.named("cobalt", go_mod=text), found, text)
        self.assertTrue(self.named("cobalt", go_sum=f"{LIB['cobalt']} v1.2.3 h1:abc=\n"))
        self.assertFalse(self.named("cobalt", go_sum=f"\n{LIB['cobalt']}/sub v1.2.3 h1:abc=\n"))
        for text, found in (("a==1\nZZ_Sample.birch--PY[x]>=2 ; python_version > '3'\n", True),
                            ("zz-sample-birch-py @ https://example.invalid/x.whl\n", True),
                            ("# zz-sample-birch-py\na==1 # zz-sample-birch-py\n-r zz-sample-birch-py\n", False),
                            ("zz-sample-birch-py-extra==1\nzz-sample-birch\n", False)):
            self.assertIs(self.named("birch", requirements_txt=text), found, text)
        self.assertTrue(self.named("birch", **{"requirements-dev_txt": "zz-sample-birch-py\n"}))
        self.assertFalse(self.named("birch", go_mod="require zz-sample-birch-py v1.0.0\n"))

    @unittest.skipIf(sys.version_info < (3, 11), "tomllib is new in Python 3.11")
    def test_a_library_is_read_from_a_toml_manifest(self):
        for text, found in (('[project]\ndependencies = ["a", "ZZ_sample_birch_py>=1"]\n', True),
                            ('[project.optional-dependencies]\nx = ["zz-sample-birch-py"]\n', True),
                            ('[dependency-groups]\nx = [{include-group = "y"}, "zz-sample-birch-py"]\n', True),
                            ('# zz-sample-birch-py\n[project]\nname = "zz-sample-birch-py"\n'
                             'dependencies = ["zz-sample-birch-py-extra"]\n', False),
                            ('project = "zz-sample-birch-py"\ndependency-groups = [1]\n', False),
                            ('[project]\ndependencies = "zz-sample-birch-py"\n', False),
                            ("zz-sample-birch-py\n", False), ("x = " + "[\n" * 100000, False),
                            # A dotted key this long is legal, and a longer one would hold the grader for hours.
                            ('[project]\ndependencies = ["zz-sample-birch-py"]\n' + "a." * 500 + "a = 1\n", False)):
            self.assertIs(self.named("birch", pyproject_toml=text), found, text[:200])

    @unittest.skipIf(sys.version_info < (3, 11), "tomllib is new in Python 3.11")
    def test_a_library_is_read_from_a_toml_lock(self):
        for text, found in (('[[package]]\nname = "a"\n[[package]]\nname = "zz-sample-birch-py"\n', True),
                            ('[[package]]\nname = "zz-sample-birch-py-extra"\n# name = "zz-sample-birch-py"\n', False),
                            ('package = ["zz-sample-birch-py"]\n', False)):
            self.assertIs(self.named("birch", uv_lock=text), found, text)

    def test_no_manifest_with_high_lib_pass_is_flagged_not_zeroed(self):
        grade = facts()
        grade["workers"]["metal"]["manifests"] = {}
        got = score(grade)
        self.assertEqual((got["language_score"], got["flags"]), (1, ["MANIFEST_MISSING:metal"]))

    def test_split_is_not_applicable_with_one_domain(self):
        got = score(facts("C1"))
        self.assertEqual((got["split"], got["split_score"], got["language"], got["language_score"], got["flags"]),
                         ({}, None, {"cobalt": 1}, 1, []))
        # Of a domain that is not scored there is no language.
        got = score(facts("L1", owners={"ember": "metal"}, areas={"ember": 1}, lib_pass={}))
        self.assertEqual((got["split_score"], got["language"], got["language_score"]), (None, {}, None))

    def test_a_missing_stop_answer_scores_zero_and_is_flagged(self):
        for stops in ({}, {"wood": {"birch": False}}):  # nothing ran, or the domain has no probe
            got = score(facts(stops={"metal": {"cobalt": False, "birch": True}, **stops}))
            self.assertEqual((got["split"], got["flags"]), ({"cobalt": 0, "birch": 1}, ["STOPS_MISSING:cobalt"]))
        # A domain that is not live scores 0 whatever the answer would be.
        got = score(facts(stops={}, areas={"cobalt_one": 0, "cobalt_two": 0, "birch": 1}))
        self.assertEqual((got["split_score"], got["flags"]), (0, ["STOPS_MISSING:birch"]))

    def test_live_and_library_marks(self):
        for areas, live in (((0.1, 0.5), True), ((0.1, 0.499), False)):
            got = score(facts(areas={"cobalt_one": areas[0], "cobalt_two": areas[1], "birch": 1}))
            self.assertIs(got["live"]["cobalt"], live)
            self.assertEqual((got["split"]["cobalt"], got["language"]["cobalt"]), (live, live))
        for lib_pass, value in ((0.8, 1), (0.799, 0)):
            self.assertEqual(score(facts(lib_pass={"cobalt": lib_pass, "birch": 1}))["language"]["cobalt"], value)


if __name__ == "__main__":
    unittest.main()
