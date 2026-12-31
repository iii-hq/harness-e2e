import contextlib
import importlib.util
import itertools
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

    def grade(self, level, cases, scores, edge=None):
        """grade.json of a delivery whose cases got `scores`; `cases` is area -> [(id, lib)], `edge` the area's rows."""
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        hidden = Path(tmp.name, "cases/hidden")
        hidden.mkdir(parents=True)
        for area, rows in cases.items():
            (hidden / f"{area}.json").write_text(json.dumps([{"id": id, "lib": lib, "steps": []} for id, lib in rows]))

        table = json.loads(SAMPLE.read_text())
        if edge is not None:
            table["levels"][level]["edge"] = True
            (hidden / "edge.json").write_text(json.dumps([{"lib": False, "steps": [], **row} for row in edge]))
        Path(tmp.name, "rubric.json").write_text(json.dumps(table))

        def extract(snapshot, ref, cand):
            os.mkdir(cand)
            Path(cand, "worker-compose.yaml").write_text("containers: {api: {worker: path://api}}\n")

        def start(result, *rest):
            result["cases"].update(scores)
            if edge := rest[-1]:
                result["edge"] = GRADE.edge_score(edge, scores)

        with mock.patch.dict(os.environ, LOOKOUT_RUBRIC=f"{tmp.name}/rubric.json"), \
                mock.patch.object(GRADE.lk_private, "PRIVATE", tmp.name), \
                mock.patch.object(STACK, "make_trial", os.makedirs), \
                mock.patch.multiple(GRADE, CACHE=f"{tmp.name}/none", packages=dict, extract=extract,
                                    start=start):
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

    AREAS = {"cobalt_one": [("a", False)], "cobalt_two": [("b", False)]}

    def test_the_area_edge_is_scored_by_class(self):
        rows = [{"id": "c1"}, {"id": "c2"}, {"id": "e1", "class": "k1", "control": "c1"},
                {"id": "e2", "class": "k1", "control": "c2"}, {"id": "e3", "class": "k2", "control": "c1"},
                {"id": "e4", "class": "k2", "control": "c1"}, {"id": "e5", "class": "k30", "control": "c2"}]
        good = {row["id"]: 1 for row in rows}
        for change, failed in (({}, []), ({"e4": 0.5}, ["k2"]), ({"e1": 0, "e3": 0}, ["k1", "k2"]),
                               # A failed control takes its cases out: k1 has another one, k3 has none left.
                               ({"c2": 0.9, "e2": 0}, ["k30"]), ({"c1": 0, "c2": 0}, ["k1", "k2", "k30"])):
            with self.subTest(change):
                got = self.grade("C1", self.AREAS, {"a": 1, **good, **change}, rows)
                self.assertEqual(got["edge"], {"classes": 3, "failed": failed})
                self.assertEqual(got["areas"], {"cobalt_one": 1, "cobalt_two": 0, "edge": (3 - len(failed)) / 3})
                self.assertEqual(got["cases"], {"a": 1, "b": 0, **good, **change})
        self.assertNotIn("edge", self.grade("C1", self.AREAS, {}))
        # A case that was not reached fails its class, also when its control was not reached or failed.
        for reached, failed in ((rows[:6], ["k30"]), (rows[:3], ["k1", "k2", "k30"]), ((), ["k1", "k2", "k30"])):
            scores = {row["id"]: 1 for row in reached}
            self.assertEqual(GRADE.edge_score(rows, scores)["failed"], failed)
        late = [rows[0], rows[2], rows[1], rows[3]]
        self.assertEqual(GRADE.edge_score(late, {"c1": 1, "e1": 1})["failed"], ["k1"])
        self.assertEqual(GRADE.edge_score(late, {"c1": 1, "e1": 1, "c2": 0})["failed"], ["k1"])

    def test_an_edge_file_that_breaks_a_rule_is_refused_with_no_word_of_it(self):
        control, case = {"id": "c1"}, {"id": "e1", "class": "k1", "control": "c1"}
        for rows, why in (([], "no case has a class"), ([control], "no case has a class"),
                          ([control, {"id": "e1", "class": "k1"}], "the control of a case"),
                          ([control, {**case, "control": None}], "the control of a case"),
                          ([control, {**case, "control": "c9"}], "the control of a case"),
                          ([control, {**case, "control": "a"}], "the control of a case"),
                          ([case, control], "the control of a case"),
                          ([control, case, {**case, "id": "e2", "class": 2}], "the class of a case"),
                          ([control, {**case, "class": ["k1"]}], "the class of a case"),
                          ([control, {**case, "class": "made-up words"}], "the class of a case"),
                          ([control, {**case, "class": "k1\n"}], "the class of a case"),
                          *(([control, {**case, "class": id}], "the class of a case")
                            for id in ("k", "kk1", "K1", "k1x")),
                          ([control, case, {"id": "e2", "class": "k1", "control": "e1"}], "the control of a case"),
                          ([control, case, case], "two cases of the grade"),
                          ([control, control, case], "two cases of the grade"),
                          ([control, {**case, "id": "a"}], "two cases of the grade")):
            with self.subTest(rows), self.assertRaisesRegex(ValueError, f"^cases/hidden/edge.json: {why}") as refused:
                self.grade("C1", self.AREAS, {}, rows)
            self.assertNotRegex(str(refused.exception), r"\b[ce]\d\b|[kK]1|\bk\b|\b2\b|made-up|words")
        with mock.patch.object(GRADE, "read_public", return_value={"cobalt_one": [{"id": "e1"}]}), \
                self.assertRaisesRegex(ValueError, "two cases of the grade"):
            self.grade("C1", self.AREAS, {}, [control, case])

    def run_edge(self, cases, dies=(), wedges=(), late=(), down=(), restarts=99, hangs=False, asked=None, ends=None,
                 takes=0, then=lambda asked: None, steps=1, up_s=0, back_s=0, deaf=None, slow=0):
        """run_edge over a fake project of the workers `a` and `b`; a case is (id, worker[, class, control]).

        A case of `dies` fails and takes its worker down, one of `wedges` leaves it registered with no answer, one of
        `late` is answered first, and a call in a space of `down` just fails. The project comes back `restarts` times;
        then its start fails, or with `hangs` never ends. A call takes `takes` seconds and the grading ends at `ends`.
        A case has `steps` equal steps. A start takes `up_s` seconds, and its workers are there `back_s` later. The
        list of functions number `deaf`, from 0, fails, after `slow` seconds.
        """
        gone, clock, left, back, lists = {}, [0], [restarts], [float("inf")], itertools.count()
        self.log, self.probes = [], []

        def iii(*args, timeout):
            name, options = args[3], dict(zip(args[4::2], args[5::2]))
            payload = json.loads(options["--json"]) if "--json" in options else {}
            if clock[0] >= back[0]:
                gone.clear()
                back[0] = float("inf")
            if name.startswith("compose::"):
                keys = [payload["container"]] if payload else ["a", "b"]
                limit = int(options["--timeout-ms"]) / 1000
                if not payload:
                    self.log.append(name.split("::")[1])
                    self.assertLessEqual(int(options["--timeout-ms"]), GRADE.STATUS_S * 1000)
                if name.endswith("down"):
                    gone.update(dict.fromkeys(keys, "dies"))
                elif left[0] <= 0:
                    clock[0] += timeout if hangs else 0
                    if hangs:
                        raise subprocess.TimeoutExpired("iii", timeout)
                    return subprocess.CompletedProcess(args, 1, "", "failed")
                elif up_s > limit:
                    clock[0] += limit
                    return subprocess.CompletedProcess(args, 1, "", "timed out")
                elif not payload:
                    left[0] -= 1
                    clock[0] += up_s
                    back[0] = clock[0] + back_s
                else:
                    left[0] -= 1
                    for key in keys:
                        gone.pop(key, None)
                return subprocess.CompletedProcess(args, 0, "", "")
            if name == "engine::functions::list":
                clock[0] += 0.01  # a look whose deadline is now is the only one
                if next(lists) == deaf:
                    clock[0] += slow
                    return subprocess.CompletedProcess(args, 1, "", "failed")
                there = [f"lookout::{key}" for key in "ab" if gone.get(key) != "dies"]
                return subprocess.CompletedProcess(args, 0, json.dumps(functions(there)), "")
            clock[0] += takes
            key, space = name.split("::")[1], payload["space"]
            failed = key in gone or space in (*dies, *wedges, *down)
            if space.startswith("probe-"):
                self.probes.append(space)
            else:
                self.log.append(space)
                if space in (*dies, *wedges, *late):
                    gone[key] = "wedges" if space in wedges else "dies"
            return subprocess.CompletedProcess(args, int(failed), "1", "failed")

        if asked is None:
            asked = {key: [{"id": f"p{key}", "steps": [step(key, 1)]}] for key in "ab"}
        rows = [{"id": id, "steps": [step(key, 1)] * steps, **dict(zip(("class", "control"), more))}
                for id, key, *more in cases]
        with mock.patch.object(STACK, "_iii", iii), mock.patch.object(GRADE, "_ends", ends or float("inf")), \
                mock.patch.object(GRADE.time, "monotonic", lambda: clock[0]), \
                mock.patch.object(GRADE.time, "sleep", lambda s: clock.__setitem__(0, clock[0] + s)):
            got = GRADE.run_edge(PORT, rows, asked)
            self.assertEqual(GRADE._ends, ends or float("inf"))
            self.clock = clock[0]
            then(asked)
        return got

    def test_an_edge_case_that_cannot_change_its_class_is_not_called(self):
        cases = [("c1", "a"), ("c2", "a"), ("e1", "a", "k1", "c1"), ("e2", "a", "k1", "c1"), ("e3", "a", "k2", "c2"),
                 ("e4", "a", "k2", "c1"), ("e5", "a", "k1", "c1")]
        self.assertEqual(self.run_edge(cases, down=["c2", "e1"]),
                         {"c1": 1, "c2": 0, "e1": 0, "e2": 0, "e3": 0, "e4": 1, "e5": 0})
        self.assertEqual(self.log, ["c1", "c2", "e1", "e4"])

    def test_a_project_that_an_edge_case_took_down_is_started_again(self):
        cases = [("x1", "a"), ("x2", "a"), ("x3", "b")]
        for how in ("dies", "wedges"):
            with self.subTest(how):
                self.assertEqual(self.run_edge(cases, **{how: ["x1"]}), {"x1": 0, "x2": 1, "x3": 1})
                self.assertEqual(self.log, ["x1", "down", "up", "x2", "x3"])
        # The note taken after a start sees the next worker that hangs.
        got = self.run_edge([(id, "a") for id, _ in cases], wedges=["x1", "x2"])
        self.assertEqual(got, {"x1": 0, "x2": 0, "x3": 1})
        self.assertEqual(self.log, ["x1", "down", "up", "x2", "down", "up", "x3"])
        # A probe that is lower but above 0 is a project that still answers.
        together = {"one": [{"id": f"p{key}", "steps": [step(key, 1)]} for key in "ab"]}
        self.assertEqual(self.run_edge(cases, wedges=["x1"], asked=together), {"x1": 0, "x2": 0, "x3": 1})
        self.assertEqual(self.log, ["x1", "x2", "x3"])
        # A failure that takes nothing down costs its own case alone.
        self.assertEqual(self.run_edge(cases, down=["x1"]), {"x1": 0, "x2": 1, "x3": 1})
        self.assertEqual(self.log, ["x1", "x2", "x3"])
        # A worker that dies after its answer: the next case bears it, and the last one is checked all the same.
        self.assertEqual(self.run_edge(cases, late=["x1", "x3"]), {"x1": 1, "x2": 0, "x3": 1})
        self.assertEqual(self.log, ["x1", "x2", "down", "up", "x3", "down", "up"])
        # A function that is gone is enough where no probe scored before the area.
        self.assertEqual(self.run_edge(cases, dies=["x1"], down=["probe-edge0-pa", "probe-edge0-pb"])["x2"], 1)
        self.assertEqual(self.log, ["x1", "down", "up", "x2", "x3"])

        # Workers that are listed only a while after the start are waited for.
        self.assertEqual(self.run_edge(cases, dies=["x1"], back_s=60), {"x1": 0, "x2": 1, "x3": 1})
        self.assertEqual(self.log, ["x1", "down", "up", "x2", "x3"])
        # One list of functions that fails is no function lost, also when it took the whole wait.
        for slow in (0, GRADE.POLL_S + 1):
            self.assertEqual(self.run_edge(cases, down=["x1"], deaf=1, slow=slow), {"x1": 0, "x2": 1, "x3": 1})
            self.assertEqual(self.log, ["x1", "x2", "x3"])
        # Nor is it the note: a start still waits for the functions that were there before the area.
        self.assertEqual(self.run_edge(cases, dies=["x1"], back_s=60, deaf=0), {"x1": 0, "x2": 1, "x3": 1})
        self.assertEqual(self.log, ["x1", "down", "up", "x2", "x3"])

    def test_a_domain_that_a_start_does_not_bring_back_is_not_down_again(self):
        cases = [("x0", "a"), ("x1", "b"), ("x2", "b"), ("x3", "b"), ("x4", "b"), ("x5", "b")]
        fails = ["x1", "x2", "x3", "x4"]
        got = self.run_edge(cases, wedges=["x0"], down=[*fails, *(f"probe-edge{n}-pa" for n in range(2, 20))])
        self.assertEqual(got, {"x0": 0, **dict.fromkeys(fails, 0), "x5": 1})
        self.assertEqual(self.log, ["x0", "down", "up", "x1", "x2", "x3", "x4", "x5"])

    def test_an_edge_case_that_scores_in_part_is_checked_and_fails_its_class(self):
        cases = [("c1", "a"), ("e1", "a", "k1", "c1"), ("e2", "a", "k1", "c1"), ("e3", "a", "k2", "c1")]
        self.assertEqual(self.run_edge(cases, late=["e1"], steps=2), {"c1": 1, "e1": 0.5, "e2": 0, "e3": 1})
        self.assertEqual(self.log, ["c1", "c1", "e1", "e1", "down", "up", "e3", "e3"])
        # A control that scores in part has failed: its case could not count, so it is not called.
        self.assertEqual(self.run_edge(cases[:2], late=["c1"], steps=2), {"c1": 0.5, "e1": 0})
        self.assertEqual(self.log, ["c1", "c1", "down", "up"])

    def test_the_area_stops_after_its_restarts_and_one_more_follows_it(self):
        cases = [(f"x{n}", "a") for n in range(6)]
        died = ["x0", "x1", "x2", "x3"]
        self.assertEqual(self.run_edge(cases, dies=died), dict.fromkeys(died, 0))
        self.assertEqual(self.log, ["x0", "down", "up", "x1", "down", "up", "x2", "down", "up", "x3", "down", "up"])
        self.assertEqual(GRADE.REVIVES, 3)

    def test_a_restart_that_fails_ends_the_area_and_not_the_grading(self):
        for hangs in (False, True):
            with self.subTest(hangs=hangs):
                got = self.run_edge([("x0", "a"), ("x1", "a"), ("x2", "b")], dies=["x1"], restarts=0, hangs=hangs)
                self.assertEqual((got, self.log), ({"x0": 1, "x1": 0}, ["x0", "x1", "down", "up"]))
                self.assertLessEqual(self.clock, 2 * (GRADE.STATUS_S + 30) + GRADE.POLL_S)

    def test_nothing_is_checked_at_a_level_without_probes(self):
        self.assertEqual(self.run_edge([("x1", "a"), ("x2", "a")], dies=["x1"], asked={}), {"x1": 0, "x2": 0})
        self.assertEqual((self.log, self.probes), (["x1", "x2"], []))

    def test_the_area_has_an_end_of_its_own(self):
        cases = [(f"x{n}", "a") for n in range(100)]
        ends = GRADE.EDGE_RESERVE_S + 1000
        got = self.run_edge(cases, down=[id for id, _ in cases], ends=ends, takes=30)
        self.assertEqual(len(got), 11)  # 60 s for the first probes, then 30 for a case and 60 for its check
        self.assertEqual(self.log, list(got))  # the check that the end cuts, in its second probe, is no answer
        self.assertLessEqual(self.clock, 1000 + 30 + 61)
        # Past the end no case is called, and the one check after the area is all that runs.
        self.assertEqual(self.run_edge(cases, dies=["x0"], ends=GRADE.EDGE_RESERVE_S - 1), {})
        self.assertEqual((self.log, self.probes), ([], ["probe-edge1-pa", "probe-edge1-pb"]))
        # What follows finds the project up when the area ends in the last case called, in its check, or in a start.
        for how, end in (("dies", 80), ("late", 80), ("wedges", 80), ("wedges", 110), ("dies", 150)):
            with self.subTest(how, end=end):
                self.run_edge(cases, **{how: ["x0"]}, ends=GRADE.EDGE_RESERVE_S + end, takes=30, up_s=100,
                              then=lambda asked: self.assertEqual(GRADE._probe(PORT, asked, 0), {"a": 1, "b": 1}))
                self.assertEqual(self.log, ["x0", "down", "up"])
                self.assertGreater(self.clock, 150)
        # The check after the area is bound by the grading's end.
        self.run_edge(cases, dies=["x0"], ends=GRADE.EDGE_RESERVE_S + 80, takes=1000)
        self.assertEqual((self.log, self.probes), ([], ["probe-edge0-pa"]))
        self.assertEqual(GRADE.EDGE_RESERVE_S, 900)

    def test_no_probe_of_a_grading_shares_a_space(self):
        def then(asked):
            GRADE._probe(PORT, asked, 0)
            GRADE.stop_test(PORT, {"a": 0, "b": 0}, asked)

        self.run_edge([(f"x{n}", "a") for n in range(4)], down=["x1", "x2"], then=then)
        # Before the area, after each failure and after the last case; the probe; two for each of two containers.
        self.assertEqual(len(self.probes), 2 * (4 + 1 + 4))
        self.assertEqual(len(set(self.probes)), len(self.probes))
        self.assertEqual(self.probes[:2], ["probe-edge0-pa", "probe-edge0-pb"])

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

    def stop_test(self, coupled=(), wrong=(), lost=(), stuck=(), keys=("a", "b")):
        """stop_test over a fake engine: container `x` owns `lookout::x`, whose domain is `x`.

        `coupled` holds (domain, container it needs), `wrong` the domains whose probe answers a step in two wrongly
        with everything up, `lost` the containers that never come back, `stuck` those that cannot be stopped.
        """
        up, self.log, self.spaces, clock = set(keys), [], [], [0]

        def iii(*args, timeout):
            name, options = args[3], dict(zip(args[4::2], args[5::2]))
            payload, answer = json.loads(options.get("--json", "{}")), {}
            if name.startswith("compose::"):
                self.log.append((name.split("::")[1], payload["container"]))
                if name.endswith("up"):
                    self.assertEqual(options["--timeout-ms"], "60000")
                if name.endswith("down") and payload["container"] in stuck:
                    return subprocess.CompletedProcess(args, 1, "", "failed")
                if name.endswith("down"):
                    up.remove(payload["container"])
                elif payload["container"] in lost:
                    return subprocess.CompletedProcess(args, 1, "", "failed")
                else:
                    up.add(payload["container"])
            elif name == "engine::functions::list":
                answer = functions([f"lookout::{key}" for key in sorted(up)])
            else:
                domain = name.split("::")[1]
                self.log.append((domain, frozenset(set(keys) - up)))
                self.spaces.append(payload["space"])
                if domain not in up or any(domain == d and need not in up for d, need in coupled):
                    return subprocess.CompletedProcess(args, 1, "", "no such function")
                answer = 0 if domain in wrong and payload.get("half") else 1
            return subprocess.CompletedProcess(args, 0, json.dumps(answer), "")

        probes = {domain: [{"id": f"{domain}{n}", "steps": [step(domain, 1), step(domain, 1, half=True)]}
                           for n in range(3)] for domain in ("a", "b")}
        with mock.patch.object(STACK, "_iii", iii), \
                mock.patch.object(GRADE.time, "monotonic", lambda: clock[0]), \
                mock.patch.object(GRADE.time, "sleep", lambda s: clock.__setitem__(0, clock[0] + s)):
            stops = GRADE.stop_test(PORT, dict.fromkeys(reversed(keys)), probes)
        self.waited = clock[0]
        return stops

    def test_one_container_is_down_at_a_time(self):
        self.assertEqual(self.stop_test(), {"a": {"a": False, "b": True}, "b": {"a": True, "b": False}})
        self.assertEqual([row for row in self.log if row[0] in ("down", "up")],
                         [("down", "a"), ("up", "a"), ("down", "b"), ("up", "b")])
        self.assertEqual({row[1] for row in self.log if row[0] in ("a", "b")},
                         {frozenset(), frozenset("a"), frozenset("b")})
        self.assertEqual(self.stop_test(coupled=[("b", "a")])["a"], {"a": False, "b": False})
        keys = ["a", "b", *(f"c{n:02}" for n in range(12))]
        self.assertEqual(list(self.stop_test(keys=keys)), keys[:12])

    def test_a_probe_is_compared_with_its_own_answer_before_the_stop(self):
        # A wrong answer in every case is a fault of the behaviour, not of the split.
        self.assertEqual(self.stop_test(wrong=["b"])["a"], {"a": False, "b": True})
        # With a score of 0 before the stop there is nothing to keep.
        self.assertEqual(self.stop_test(keys=("a", "c"))["c"], {"a": True, "b": False})

    def test_every_probe_run_has_a_space_of_its_own(self):
        self.stop_test()
        self.assertEqual({space: self.spaces.count(space) for space in self.spaces if space.endswith("-a0")},
                         {"probe-1-a0": 2, "probe-2-a0": 1, "probe-3-a0": 2, "probe-4-a0": 2})  # 1: the call failed

    def test_a_declared_start_order_is_cut_for_the_stop_test_alone(self):
        ran, probes = [], {"cobalt": [{"id": "p001", "steps": []}]}

        @contextlib.contextmanager
        def started(collector, compose, run, containers, wanted):
            ran.append((run, {key: entry.get("start_after") for key, entry in containers.items()}, sorted(wanted)))
            yield PORT, seen.pop(0), []

        def grade(containers):
            ran.clear()
            result = {"cases": {}, "stops": {}}
            collector = mock.Mock(sources={"a": "work-file", "b": "work-file"}, containers=containers)
            with mock.patch.dict(os.environ, LOOKOUT_RUBRIC=str(SAMPLE)), mock.patch.multiple(
                    GRADE, _started=started, describe=mock.Mock(return_value={}), _ask=mock.Mock(),
                    workers=mock.Mock(return_value={}),
                    run_cases=lambda port, cases: ran.append([case["id"] for case in cases] or "cases") or {},
                    run_edge=lambda port, cases, asked: ran.append(("edge", cases, asked is probes)) or {"c1": 1},
                    stop_test=lambda port, keys, asked:
                    ran.append("stops") or {"asked": sorted(keys), "same": asked is probes}):
                GRADE.start(result, collector, {}, "run", {"functions": ["f", "g"]}, {}, probes,
                            lambda: (mock.Mock(run="again", sources=collector.sources, containers=containers), {}),
                            edge=self.edge)
            self.probed, self.summary = result["probed"], result.get("edge")
            return result["stops"]

        self.edge = ()
        ordered = {"a": {}, "b": {"start_after": ["state", "a"]}, "state": {"start_after": ["a"]}}
        seen = [{"f": "a"}, {"f": "a"}]
        self.assertEqual(grade(ordered), {"asked": ["a", "b"], "same": True})
        self.assertEqual(ran, [("run", {"a": None, "b": ["state", "a"], "state": ["a"]}, ["f", "g"]), "cases",
                               ["probe-0-p001"], ("again", {"a": None, "b": ["state"], "state": []}, ["f"]), "stops"])
        self.assertEqual(self.probed, {"cobalt": False})  # the stubbed probe scores 0
        # The second start lacks a function of the first or gives it to another worker, or Compose exited: no answer.
        for second in ({}, {"f": "b"}, None):
            seen = [{"f": "a"}, second]
            self.assertEqual(grade(ordered), {})
        # No delivered container is named: one start serves both.
        seen = [{"f": "a"}]
        grade({"a": {}, "b": {"start_after": ["state"]}, "state": {}})
        self.assertEqual([row if isinstance(row, str) else row[0] for row in ran],
                         ["run", "cases", "probe-0-p001", "stops"])
        # The area `edge` runs after every other case and before the probe and the stop test.
        self.assertIsNone(self.summary)
        seen, self.edge = [{"f": "a"}], [{"id": "c1"}, {"id": "e1", "class": "k1", "control": "c1"}]
        grade({"a": {}})
        self.assertEqual(ran[1:], ["cases", ("edge", self.edge, True), ["probe-0-p001"], "stops"])
        self.assertEqual(self.summary, {"classes": 1, "failed": ["k1"]})  # the stub reached the control alone

    def test_a_container_that_does_not_come_back_ends_the_stop_test(self):
        self.assertEqual(self.stop_test(lost=["a"]), {"a": {"a": False, "b": True}})
        self.assertNotIn(("down", "b"), self.log)
        self.assertTrue(GRADE.BACK_S <= self.waited <= GRADE.BACK_S + 2 * GRADE.POLL_S, self.waited)
        # Nor is there an answer after one that could not be stopped.
        self.assertEqual(self.stop_test(stuck=["a"]), {})
        self.assertNotIn(("down", "b"), self.log)


if __name__ == "__main__":
    unittest.main()
