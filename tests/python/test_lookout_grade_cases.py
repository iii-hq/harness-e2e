import importlib.util
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SAMPLE = ROOT / "tests/python/fixtures/lookout/rubric-sample.json"
PORT = 47100


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/lookout/{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


GRADE = load("lk_grade")
STACK = GRADE.lk_stack


def step(name, expected, mode="exact", **payload):
    return {"function": f"lookout::{name}", "payload": payload, "expected": expected, "compare": mode}


def functions(names):
    return {"functions": [{"function_id": n, "namespace": "default", "worker_name": "api"} for n in names]}


class LookoutGradeCases(unittest.TestCase):
    def setUp(self):
        self.answers, self.events = {}, []
        for patch in (mock.patch.object(STACK, "_iii", self.iii),
                      mock.patch.object(GRADE.time, "sleep", lambda s: self.events.append(s))):
            patch.start()
            self.addCleanup(patch.stop)

    def iii(self, *args, timeout):
        """Gives a function's next answer: an exception, what a failed call prints, or JSON."""
        self.assertEqual(args[:3], ("call", "--engine", f"ws://127.0.0.1:{PORT}"))
        name, options = args[3], dict(zip(args[4::2], args[5::2]))
        self.events.append(name)
        answer = self.answers[name].pop(0)
        if isinstance(answer, Exception):
            raise answer
        if isinstance(answer, str):
            return subprocess.CompletedProcess(args, 1, "", answer)
        if name.startswith("compose::"):  # `iii call` draws their progress and prints no answer
            return subprocess.CompletedProcess(args, 0, "", "stopped")
        if name.startswith("lookout::"):
            self.assertEqual(options["--timeout-ms"], "30000")
            self.payload = json.loads(options["--json"])
        return subprocess.CompletedProcess(args, 0, json.dumps(answer), "")

    def grade(self, level, cases, scores):
        """grade.json of a delivery whose cases got `scores`; `cases` is area -> [(id, lib)]."""
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        hidden = Path(tmp.name, "cases/hidden")
        hidden.mkdir(parents=True)
        for area, rows in cases.items():
            (hidden / f"{area}.json").write_text(json.dumps([{"id": id, "lib": lib, "steps": []} for id, lib in rows]))

        def extract(snapshot, ref, cand):
            os.mkdir(cand)
            Path(cand, "worker-compose.yaml").write_text("containers: {api: {worker: path://api}}\n")

        with mock.patch.dict(os.environ, LOOKOUT_RUBRIC=str(SAMPLE)), \
                mock.patch.object(GRADE.lk_private, "PRIVATE", tmp.name), \
                mock.patch.object(STACK, "make_trial", os.makedirs), \
                mock.patch.multiple(GRADE, CACHE=f"{tmp.name}/none", packages=dict, extract=extract,
                                    start=lambda result, *_: result["cases"].update(scores)):
            GRADE.grade(f"{tmp.name}/work.tar", "work", f"{tmp.name}/out", level)
        return json.loads(Path(tmp.name, "out/grade.json").read_text())

    def test_float_tolerance_is_1e_6(self):
        self.assertEqual(GRADE.compare("float:1e-6", 1.0000005, 1), 1)
        self.assertEqual(GRADE.compare("float:1e-6", 1.000002, 1), 0)

    def test_compare_follows_the_definition_of_each_mode(self):
        self.assertEqual(GRADE.compare.__code__.co_filename, str(ROOT / "scripts/lookout/seed/run-public-tests"))
        error = {"error": {"type": "bad_data", "message": "a"}}
        for mode in ("exact", "json-canonical", "float:1e-6", "set"):
            for got, expected, score in (
                    (error, {"error": {"type": "bad_data", "message": "b"}}, 1),
                    (error, {"error": {"type": "execution", "message": "a"}}, 0), ([1], error, 0),
                    ({"a": 1, "b": {"c": 2, "d": 3}}, {"b": {"d": 3, "c": 2}, "a": 1}, 1),
                    ({"message": "a"}, {"message": "b"}, 0), ([True], [1], 0), ([None], [0], 0)):
                self.assertEqual(GRADE.compare(mode, got, expected), score, (mode, got, expected))
        for mode, got, expected, score in (
                ("exact", ["a", "b"], ["a", "b"], 1), ("exact", ["b", "a"], ["a", "b"], 0),
                ("exact", 1.0, 1, 0),
                ("json-canonical", {"a": [1.0]}, {"a": [1]}, 1), ("json-canonical", [2, 1], [1, 2], 0),
                ("json-canonical", 1.0000001, 1, 0),
                ("float:1e-6", [1, 2, 3, 5], [1, 2, 3, 4], 0.75), ("float:1e-6", 1e9 + 500, 1e9, 1),
                ("float:1e-6", 5e-7, 0, 1), ("float:1e-6", {"a": "x", "b": 1}, {"a": "y", "b": 1}, 0),
                ("float:1e-6", {"a": 1}, {"a": 1, "b": 2}, 0), ("float:1e-6", {"a": 1, "b": 2}, {"a": 1}, 0),
                ("float:1e-6", [1, 2], [1, 2, 3], 0), ("float:1e-6", ["1", 2], [1, 2], 0),
                ("float:1e-6", ["NaN", 1], ["+Inf", 1], 0), ("float:1e-6", {"a": ["x", None]}, {"a": ["x", None]}, 1),
                ("set", ["b", "a"], ["a", "b"], 1), ("set", [1.0, 2, 3], [1, 2, 4], 0.5),
                ("set", [{"a": 1, "b": 2}], [{"b": 2.0, "a": 1}], 1), ("set", [], ["a"], 0), ("set", [], [], 1)):
            self.assertEqual(GRADE.compare(mode, got, expected), score, (mode, got, expected))

    def test_a_timeout_scores_the_step_zero_and_ends_the_case(self):
        for failure in ("timed out after 30000 ms", subprocess.TimeoutExpired("iii", 60)):
            self.events.clear()
            self.answers = {"lookout::a": [{"n": 1}, {"n": 1}], "lookout::b": [failure], "lookout::c": [{"n": 3}]}
            self.assertEqual(GRADE.run_cases(PORT, [
                {"id": "x-0001", "steps": [step("a", {"n": 1}), step("b", {"n": 2}), step("c", {"n": 3})]},
                {"id": "x-0002", "steps": [step("a", {"n": 1}, q="é")]}]), {"x-0001": 1 / 3, "x-0002": 1})
            self.assertEqual(self.events, ["lookout::a", "lookout::b", "lookout::a"])
            self.assertEqual(self.payload, {"q": "é", "space": "x-0002"})
        # A wrong answer does not end the case, and each step is compared in its own mode.
        self.answers = {"lookout::a": [{"n": 2}], "lookout::b": [[1, 9]]}
        self.assertEqual(GRADE.run_cases(PORT, [
            {"id": "x-0003", "steps": [step("a", {"n": 1}), step("b", [1, 2], "float:1e-6")]}]), {"x-0003": 0.25})
        # A case with a mode that does not exist is the grader's error, not the delivery's.
        self.answers = {"lookout::a": [1]}
        with self.assertRaisesRegex(ValueError, "unknown mode"):
            GRADE.run_cases(PORT, [{"id": "x-0004", "steps": [step("a", 1, "float")]}])

    def test_area_is_the_mean_of_its_cases(self):
        got = self.grade("C1", {"cobalt_one": [("a", False), ("b", False), ("c", False), ("d", False)],
                                "cobalt_two": [("e", False)]}, {"a": 1, "b": 0.5, "e": 0.25})
        self.assertEqual(got["areas"], {"cobalt_one": 0.375, "cobalt_two": 0.25})
        self.assertEqual(got["cases"], {"a": 1, "b": 0.5, "c": 0, "d": 0, "e": 0.25})
        with self.assertRaisesRegex(ValueError, "no hidden case"):
            self.grade("C1", {"cobalt_one": [("a", False)], "cobalt_two": []}, {})

    def test_lib_pass_counts_only_library_cases(self):
        got = self.grade("C1", {"cobalt_one": [("a", True), ("b", True), ("c", True), ("d", False)],
                                "cobalt_two": [("e", True), ("f", False)]}, {"a": 1, "b": 1, "d": 1, "f": 1})
        self.assertEqual(got["lib_pass"], {"cobalt": 0.5})
        got = self.grade("L3", {"birch": [("a", True)], "ember": [("b", False)]}, {"b": 1})
        self.assertEqual(got["lib_pass"], {"birch": 0})

    def test_durability_cases_restart_the_project_between_steps(self):
        there = [f"lookout::f{n}" for n in range(20)]
        case = {"id": "flows-0001", "steps": [step("put", {}), {"grader": "restart"}, step("get", 1)]}
        listing = "engine::functions::list"
        self.answers = {"lookout::put": [{}], "lookout::get": [1], "compose::down": [{}], "compose::up": [{}],
                        listing: [functions(there), functions(there[:19]), functions(there)]}
        self.assertEqual(GRADE.run_cases(PORT, [case]), {"flows-0001": 1})
        self.assertEqual(self.events, ["lookout::put", listing, 10, "compose::down", "compose::up",
                                       listing, GRADE.POLL_S, listing, "lookout::get"])
        # Without a restart the read proves nothing.
        self.answers = {"lookout::put": [{}], "compose::down": ["busy"], listing: [functions(there)]}
        self.assertEqual(GRADE.run_cases(PORT, [case]), {"flows-0001": 0.5})


if __name__ == "__main__":
    unittest.main()
