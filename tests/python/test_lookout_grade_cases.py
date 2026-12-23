import contextlib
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
                    stop_test=lambda port, keys, asked:
                    ran.append("stops") or {"asked": sorted(keys), "same": asked is probes}):
                GRADE.start(result, collector, {}, "run", {"functions": ["f", "g"]}, {}, probes,
                            lambda: (mock.Mock(run="again", sources=collector.sources, containers=containers), {}))
            self.probed = result["probed"]
            return result["stops"]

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

    def test_a_container_that_does_not_come_back_ends_the_stop_test(self):
        self.assertEqual(self.stop_test(lost=["a"]), {"a": {"a": False, "b": True}})
        self.assertNotIn(("down", "b"), self.log)
        self.assertTrue(GRADE.BACK_S <= self.waited <= GRADE.BACK_S + 2 * GRADE.POLL_S, self.waited)
        # Nor is there an answer after one that could not be stopped.
        self.assertEqual(self.stop_test(stuck=["a"]), {})
        self.assertNotIn(("down", "b"), self.log)


if __name__ == "__main__":
    unittest.main()
