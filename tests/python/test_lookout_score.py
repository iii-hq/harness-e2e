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
RUBRIC["levels"]["T1"] = {"name": "one", "domains": ["amber"], "limit_min": 45}  # its one row is Rust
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


def product(**changes):
    """The facts of the full product: a worker per domain, in the runtime of the domain's first row."""
    names = RUBRIC["levels"]["L4"]["domains"]
    rows = {name: (RUBRIC["domains"][name]["accepted"] or [{"runtime": "node"}])[0] for name in names}
    return facts("L4", {name: name for name in names}, **{
        "workers": {name: {"runtime": row["runtime"], "manifests": {}, "locks": {}} for name, row in rows.items()},
        "areas": {**{area: 1 for name in names for area in RUBRIC["domains"][name]["areas"]}, "flows": 1},
        "lib_pass": {name: 1 for name in names if RUBRIC["domains"][name]["scored"]}, **changes})


def slice_l3(**changes):
    """The facts of the split level: birch, whose language is scored, and ember, whose language is not."""
    return facts("L3", **{"owners": {"birch": "wood", "ember": "ash"}, "areas": {"birch": 1, "ember": 1},
                          "lib_pass": {"birch": 1}, **changes})


def score(grade):
    return SCORE.score(grade, RUBRIC)


def milestones(grade):
    with mock.patch.object(SCORE.lk_private, "rubric", return_value=RUBRIC):
        return SCORE.milestones(grade, score(grade))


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

    def test_six_stub_workers_score_zero_split(self):
        grade = product()
        grade.update(areas=dict.fromkeys(grade["areas"], 0), lib_pass=dict.fromkeys(grade["lib_pass"], 0))
        got = score(grade)
        self.assertEqual((len(got["partition"]), set(got["live"].values()), got["split_score"],
                          got["language_score"], got["flags"]), (6, {False}, 0, 0, []))

    def test_forwarders_over_a_monolith_fail_the_stop_test(self):
        grade = product()
        self.assertEqual(score(grade)["split_score"], 1)
        grade["containers"]["core"] = {}
        grade["stops"]["core"] = dict.fromkeys(RUBRIC["levels"]["L4"]["domains"], False)
        got = score(grade)
        self.assertEqual((got["split_score"], got["language_score"]), (0, 1))
        self.assertTrue(all(len(row["domains"]) == 1 for row in got["partition"]))

    def test_more_than_twelve_containers_are_flagged(self):
        for count, flags in ((12, []), (13, ["OVERSPLIT"])):
            grade = facts()
            for n in range(count - 2):
                grade["containers"][f"spare-{n}"] = {}
                grade["stops"][f"spare-{n}"] = {"cobalt": True, "birch": True}
            self.assertEqual(score(grade)["flags"], flags)

    def test_a_domain_that_falls_with_another_container_loses_its_split(self):
        stops = facts()["stops"]
        core = {"containers": {"metal": {}, "wood": {}, "core": {}}}
        got = score(facts(**core, stops={**stops, "core": {"cobalt": False, "birch": False}}))
        self.assertEqual((got["split_score"], got["flags"]), (0, []))
        got = score(facts(**core, stops={**stops, "core": {"cobalt": True, "birch": False}}))
        self.assertEqual((got["split"], got["split_score"]), ({"cobalt": 1, "birch": 0}, 0.5))

    def test_a_domain_with_no_other_container_still_needs_its_probe(self):
        alone = {"owners": {"cobalt": "metal"}, "areas": {"cobalt_one": 1, "cobalt_two": 1, "birch": 0}}
        # A grade written before the field scores as it did.
        for change, split in (({"probed": {"cobalt": False}}, 0), ({"probed": {"cobalt": True}}, 1), ({}, 1)):
            got = score(facts(**alone, **change))
            self.assertEqual((got["live"]["cobalt"], got["split"]), (True, {"cobalt": split, "birch": 0}), change)
        # With another container to stop, its answer is the test.
        self.assertEqual(score(facts(probed={"cobalt": False, "birch": False}))["split_score"], 1)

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

    def test_incidents_never_enters_the_language_score(self):
        for grade, scored in ((slice_l3(), 1), (product(), 5)):
            got = score(grade)
            self.assertEqual((got["live"]["ember"], len(got["language"]), got["language_score"]), (True, scored, 1))
            self.assertNotIn("ember", got["language"])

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

    def holds(self, runtime, name, text):
        """Whether a Node worker of birch, or a Rust worker of amber, names its library in this one file."""
        level, domain = {"node": ("L2", "birch"), "rust": ("T1", "amber")}[runtime]
        kind = "locks" if name in ("package-lock.json", "Cargo.lock") else "manifests"
        worker = {"runtime": runtime, "manifests": {}, "locks": {}, kind: {name: text}}
        flags = score(facts(level, {domain: "w"}, areas={domain: 1}, lib_pass={domain: 1},
                            workers={"w": worker}))["flags"]
        self.assertIn(flags, ([], ["MANIFEST_MISSING:w"]))
        return not flags

    def test_a_library_is_read_from_a_node_manifest_or_lock(self):
        lib = "zz-sample-birch"
        for data, found in (({"dependencies": {"a": "1", lib: "^1"}}, True),
                            ({"optionalDependencies": {lib: "1"}}, True),
                            ({"peerDependencies": {lib: "1"}}, True), ({"devDependencies": {lib: "1"}}, True),
                            ({"dependencies": {"charts": f"npm:{lib}@1.0.0"}}, True),
                            ({"dependencies": {"charts": f"npm:@a/{lib}@1.0.0"}}, False),
                            ({"dependencies": {lib: "npm:other@1.0.0"}}, False),
                            ({"name": lib, "description": lib, "dependencies": {f"{lib}-extra": "1", "a": lib}}, False),
                            ({"dependencies": [lib]}, False), ({"dependencies": {lib: None}}, True), ([lib], False)):
            self.assertIs(self.holds("node", "package.json", json.dumps(data)), found, data)
        for packages, found in (({"": {}, f"node_modules/{lib}": {"version": "1.0.0"}}, True),
                                ({f"node_modules/a/node_modules/{lib}": {}}, True),
                                ({"node_modules/charts": {"name": lib}}, True),
                                ({f"node_modules/{lib}": {"name": "other"}}, False),
                                ({"": {"name": lib}, lib: {"name": lib}, f"node_modules/@a/{lib}": {}}, False),
                                ({f"node_modules/{lib}/node_modules/a": {}}, False), ([lib], False)):
            text = json.dumps({"name": lib, "lockfileVersion": 3, "packages": packages})
            self.assertIs(self.holds("node", "package-lock.json", text), found, packages)
        good = json.dumps({"dependencies": {lib: "1"}})
        for text in ("", good[:-1], f"// a comment\n{good}", "[" * 1000000):
            self.assertFalse(self.holds("node", "package.json", text), text[:80])
            self.assertFalse(self.holds("node", "package-lock.json", text), text[:80])
        # A number of a million digits must not hold the grader: converting it takes a time quadratic in them.
        self.assertTrue(self.holds("node", "package.json", good[:-1] + ', "x": ' + "9" * 1000000 + "}"))
        self.assertFalse(self.holds("node", "Cargo.toml", good))

    @unittest.skipIf(sys.version_info < (3, 11), "tomllib is new in Python 3.11")
    def test_a_library_is_read_from_a_cargo_manifest(self):
        lib = "zz-sample-amber"
        for text, found in ((f'[dependencies]\na = "1"\n{lib} = "0.1"\n', True),
                            (f'[dependencies]\n{lib} = {{ version = "0.1", features = ["x"] }}\n', True),
                            (f'[dependencies.{lib}]\nversion = "0.1"\n', True),
                            (f'[target."cfg(unix)".dependencies]\n{lib} = "0.1"\n', True),
                            (f'[dependencies]\nremap = {{ package = "{lib}", version = "0.1" }}\n', True),
                            (f'[dependencies]\n{lib} = {{ package = "other", version = "0.1" }}\n', False),
                            (f'# {lib} = "0.1"\n[package]\nname = "{lib}"\n[dependencies]\n{lib}-extra = "1"\n', False),
                            (f'[dependencies]\nzz_sample_amber = "1"\n[features]\n{lib} = []\n', False),
                            (f'dependencies = ["{lib}"]\ntarget = "{lib}"\n', False),
                            (f'target.a = "{lib}"\n', False), (f"[dependencies]\n{lib} = \n", False)):
            self.assertIs(self.holds("rust", "Cargo.toml", text), found, text)

    @unittest.skipIf(sys.version_info < (3, 11), "tomllib is new in Python 3.11")
    def test_a_library_named_only_in_the_lock_file_counts(self):
        source = 'source = "registry+https://example.invalid/index"\n'
        for text, found in ((f'version = 4\n[[package]]\nname = "zz-sample-amber"\nversion = "0.1.0"\n{source}', True),
                            (f'[[package]]\nname = "zz-sample-amber-extra"\n{source}', False),
                            # The worker's own package has no source.
                            ('[[package]]\nname = "zz-sample-amber"\nversion = "0.0.0"\n', False),
                            ('package = ["zz-sample-amber"]\n', False)):
            self.assertIs(self.holds("rust", "Cargo.lock", text), found, text)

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

    def test_a_monolith_at_l3_reaches_lang_and_fails_own(self):
        grade = slice_l3(owners={"birch": "wood", "ember": "wood"})
        self.assertEqual(milestones(grade), {
            "start": "graded", "flows": None,
            "domains": {"birch": {"reg": True, "live": True, "lang": True, "own": False, "why": None},
                        "ember": {"reg": True, "live": True, "lang": None, "own": False, "why": None}},
            "counts": {"reg": [2, 2], "live": [2, 2], "lang": [1, 1], "own": [0, 2]},
            "pass": False, "fail": ["own:birch", "own:ember"]})
        got = milestones(slice_l3())
        self.assertEqual((got["pass"], got["fail"], got["counts"]["own"]), (True, [], [2, 2]))

    def test_an_unregistered_domain_carries_its_container_outcome(self):
        failed = {"build": "OK", "ready_code": "STARTUP_TIMEOUT", "lang_files": ["Cargo.toml"]}
        ready = {"build": None, "ready_code": "READY", "lang_files": ["package.json"]}
        grade = slice_l3(containers={"wood": failed, "ash": ready}, areas={"birch": 0, "ember": 1},
                         lib_pass={"birch": 0})
        for name in RUBRIC["domains"]["birch"]["functions"]:
            del grade["registered"][name]
        got = milestones(grade)
        self.assertEqual(got["domains"]["birch"], {
            "reg": False, "live": False, "lang": False, "own": False,
            "why": {"wood": {"code": "STARTUP_TIMEOUT", "lang_files": ["Cargo.toml"]}}})
        self.assertEqual((got["domains"]["ember"]["why"], got["counts"]["reg"]), (None, [1, 2]))
        self.assertEqual(got["fail"], ["reg:birch", "area:birch", "lang:birch", "own:birch"])
        # One function missing is enough, and the container that owns the others is named too.
        grade = slice_l3(containers={"wood": ready, "ash": ready, "spare": failed})
        del grade["registered"][RUBRIC["domains"]["birch"]["functions"][0]]
        self.assertEqual(list(milestones(grade)["domains"]["birch"]["why"]), ["wood", "spare"])
        # A monolith that registered only the other domain is still the container to name.
        grade = slice_l3(owners={"birch": "wood", "ember": "wood"}, containers={"wood": ready})
        for name in RUBRIC["domains"]["birch"]["functions"]:
            del grade["registered"][name]
        self.assertEqual(milestones(grade)["domains"]["birch"]["why"],
                         {"wood": {"code": "READY", "lang_files": ["package.json"]}})
        # A delivery with nothing to start has no container to name: `start` says where it stopped.
        got = milestones(facts("L1", {"ember": "ash"}, stage="compose", registered={}, containers={}, workers={},
                               areas={"ember": 0}, lib_pass={}, stops={}))
        self.assertEqual((got["start"], got["domains"]["ember"]["why"], got["counts"]["own"], got["fail"]),
                         ("compose", {}, [0, 0], ["start", "reg:ember", "area:ember"]))

    def test_pass_marks_per_level(self):
        # A mean of cases that is exactly the mark reaches it, though its float is a little under.
        for area, failed in ((0.7, []), (sum([0.7] * 24) / 24, []), (0.699, ["area:ember"])):
            got = milestones(facts("L1", {"ember": "ash"}, areas={"ember": area}, lib_pass={}))
            self.assertEqual((got["pass"], got["fail"]), (not failed, failed))
            self.assertEqual(milestones(slice_l3(areas={"birch": 1, "ember": area}))["fail"], failed)
        for lib_pass, failed in ((0.8, []), (0.799, ["lang:birch"])):
            grade = facts("L2", {"birch": "wood"}, areas={"birch": 0.7}, lib_pass={"birch": lib_pass})
            self.assertEqual(milestones(grade)["fail"], failed)
        # Each area has its own mark, where a mean of the two would pass.
        got = milestones(facts(areas={"cobalt_one": 1, "cobalt_two": 0.6, "birch": 1}))
        self.assertEqual(got["fail"], ["area:cobalt_two"])
        for live, reached in ((0.3, True), (0.299, False)):
            got = milestones(facts("L1", {"ember": "ash"}, areas={"ember": live}, lib_pass={}))
            self.assertEqual((got["domains"]["ember"]["live"], got["counts"]["live"]), (reached, [int(reached), 1]))
        for flows, reached in ((0.3, True), (0.3 - 1e-16, True), (0.299, False)):
            grade = product()
            grade["areas"]["flows"] = flows
            self.assertIs(milestones(grade)["flows"], reached)
        # The full product passes on the mean of its areas alone.
        for area, failed in ((0.7, []), (0.699, ["built"])):
            grade = product(stops={})
            grade["areas"] = dict.fromkeys(grade["areas"], area)
            got = milestones(grade)
            self.assertEqual((got["pass"], got["fail"], got["counts"]["own"]), (not failed, failed, [0, 6]))
        grade = product()
        grade["areas"]["birch"] = 0
        got = milestones(grade)
        self.assertEqual((got["pass"], got["fail"]), (True, []))


if __name__ == "__main__":
    unittest.main()
