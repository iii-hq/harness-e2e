import contextlib
import importlib.util
import io
import json
import os
import shutil
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

SCRIPT = Path(__file__).parents[2] / "scripts" / "memory_gain.py"
SPEC = importlib.util.spec_from_file_location("memory_gain", SCRIPT)
assert SPEC and SPEC.loader
memory_gain = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(memory_gain)

MODEL = "deepseek/deepseek-flash"
STALE, REWORDED = "memory_consolidation_stale_fact", "memory_consolidation_reworded_fact"


def scenario(scenario_id, klass, scores, prefix, measurements=(), answers=None):
    """One scenario of a results.json, a run per score; `answers` are the
    points each run's answer criteria awarded, its score when absent."""
    entry = {"scenario_id": scenario_id, "behavior_sha256": f"sha:{scenario_id}", "runs": [
        {"attempt_id": f"{prefix}-{scenario_id}-{index}", "cause": "evaluated", "technical": "valid",
         "completion": "completed", "score": score, "cost": {"subject_usd": 0.01}, "wall_time_ms": 1000,
         "scenario_measurements": [{"id": key, "value": value, "unit": "count", "origin": "observed"}
                                   for key, value in [*measurements, ("memory_answer_points", answer)]]}
        for index, (score, answer) in enumerate(zip(scores, answers or scores))
    ]}
    if klass:
        entry["class"] = klass
    return entry


def measure(entry, index, key, value):
    """Run `index` of a scenario entry with measurement `key` set to `value`."""
    run = entry["runs"][index]
    run["scenario_measurements"] = [m for m in run["scenario_measurements"] if m["id"] != key] + [
        {"id": key, "value": value, "unit": "count", "origin": "observed"}]


def write_arm(directory, scenarios):
    """An arm as a run's root bundle lays it out: a group's results and the
    root's, which repeats them."""
    for place in ("campaign/case-a", "campaign"):
        (directory / place).mkdir(parents=True, exist_ok=True)
        (directory / place / "results.json").write_text(json.dumps({"schema": "results", "scenarios": scenarios}))


def arms(off_tokens=0, consolidated=True):
    """The scenarios of each arm: memory raises four lookup answers from 20 to
    80, the two consolidation cases among them, and the long message answers
    nothing on either arm. The synthesis case answers the same on both arms,
    and only memory's run scores its rule injection. Every consolidated run
    superseded one memory, by the semantic judge."""
    def build(prefix, lookup, rule, measurements=()):
        return [
            scenario("memory_value_project", "lookup", lookup, prefix, measurements),
            scenario("memory_rule_fit", "synthesis", rule, prefix, measurements, answers=[30, 30, 30]),
            scenario("memory_small_talk", None, [100, 100, 100], prefix, measurements),
            scenario("memory_precise_port", "lookup", lookup, prefix, measurements),
            scenario("memory_precise_long_message", "lookup", [30, 30, 30], prefix, measurements,
                     answers=[0, 0, 0]),
            scenario(STALE, "lookup", lookup, prefix, measurements),
            scenario(REWORDED, "lookup", lookup, prefix, measurements),
        ]
    built = {
        "memory-off": build("off", [20, 20, 20], [30, 30, 30], [("memory_injected_tokens", off_tokens)]),
        "memory": build("on", [80, 80, 80], [60, 60, 60], [("memory_injected_tokens", 12)]),
    }
    if consolidated:
        built["memory-consolidated"] = build("cons", [80, 80, 80], [60, 60, 60], [
            ("memory_consolidation_superseded", 1), ("memory_consolidation_llm_calls", 0),
            ("memory_consolidation_notes", 1), ("memory_consolidation_semantic", 1)])
    return built


class MemoryGainTest(unittest.TestCase):
    def run_main(self, built, compare=None, unmeasured=()):
        """main() on runs whose downloads are the built arms, plus `unmeasured`
        records; its exit code and report."""
        runs = [{"model": MODEL, "arm": arm, "run_url": f"https://github.com/iii-hq/harness-e2e/actions/runs/{i}"}
                for i, arm in enumerate(built)] + list(unmeasured)

        def download(run_url, directory):
            write_arm(directory, built[runs[int(run_url.rsplit("/", 1)[1])]["arm"]])

        with tempfile.TemporaryDirectory() as output, \
                patch.object(memory_gain, "download", download), \
                patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": ""}), \
                contextlib.redirect_stdout(io.StringIO()):
            patches = [patch.object(memory_gain, "compare", compare)] if compare else []
            with contextlib.ExitStack() as stack:
                for active in patches:
                    stack.enter_context(active)
                code = memory_gain.main(["--runs", json.dumps(runs), "--output", output])
            report = json.loads(Path(output, "memory-gain.json").read_text())
            text = Path(output, "memory-gain.md").read_text()
        return code, report, text

    @staticmethod
    def fake_compare(a, b):
        return {"verdict": "better", "qualifier": None, "quality": {"state": "improved", "a": 1.0, "b": 2.0,
                "delta": 1.0, "tests": 1}, "cost": {"relative": 0.0}, "tests": [], "dropped": [], "warnings": []}

    @classmethod
    def counting_compare(cls, a, b):
        """fake_compare with the runner's tests: those both sides scored, each
        with its mean score and scored runs per side, a run read once."""
        scores = [{}, {}]
        for side, path in zip(scores, (a, b)):
            for _, document in memory_gain.documents(path):
                for entry in document["scenarios"]:
                    side.setdefault((entry["scenario_id"], entry["behavior_sha256"]), {}).update(
                        {run["attempt_id"]: run["score"] for run in entry["runs"] if run["score"] is not None})
        tests = [{"scenario": key[0], "behavior": key[1], "runs": {"a": len(runs), "b": len(scores[1][key])},
                  "a": sum(runs.values()) / len(runs), "b": sum(scores[1][key].values()) / len(scores[1][key])}
                 for key, runs in scores[0].items() if runs and scores[1].get(key)]
        return {**cls.fake_compare(a, b), "tests": tests}

    def test_split_keeps_what_the_row_accepts_and_says_when_nothing_is_left(self):
        with tempfile.TemporaryDirectory() as directory:
            arm, out = Path(directory, "arm"), Path(directory, "out")
            write_arm(arm, arms()["memory"])
            self.assertTrue(memory_gain.split(arm, lambda s: s.get("class") == "lookup", out / "lookup"))
            kept = json.loads((out / "lookup/campaign/case-a/results.json").read_text())
            self.assertEqual([s["scenario_id"] for s in kept["scenarios"]],
                             ["memory_value_project", "memory_precise_port", "memory_precise_long_message",
                              STALE, REWORDED])
            self.assertEqual(kept["schema"], "results")
            self.assertFalse(memory_gain.split(arm, lambda s: s.get("class") == "nothing", out / "none"))
            self.assertFalse((out / "none").exists())

    def test_a_run_scores_its_answer_points_and_no_score_without_them(self):
        run = {"score": 60, "scenario_measurements": [{"id": "memory_answer_points", "value": 30}]}
        self.assertEqual(memory_gain.answered(run)["score"], 30)
        self.assertIsNone(memory_gain.answered({"score": 60, "scenario_measurements": []})["score"])
        with tempfile.TemporaryDirectory() as directory:
            arm, out = Path(directory, "arm"), Path(directory, "out")
            write_arm(arm, arms()["memory"])
            memory_gain.split(arm, memory_gain.rows()["synthesis"], out)
            kept = json.loads((out / "campaign/results.json").read_text())
            self.assertEqual([run["score"] for run in kept["scenarios"][0]["runs"]], [30, 30, 30])

    def test_the_rows_hold_the_classed_cases_and_the_module_rows_read_the_plan(self):
        self.assertEqual(len(memory_gain.module("memory-precise")), 6)
        self.assertEqual(memory_gain.module("memory-consolidation"), [STALE, REWORDED])
        rows = memory_gain.rows()
        self.assertTrue(rows["precise"]({"scenario_id": "memory_precise_port", "class": "lookup"}))
        self.assertFalse(rows["precise"]({"scenario_id": "memory_value_project", "class": "lookup"}))
        long_message = {"scenario_id": "memory_precise_long_message", "class": "lookup"}
        self.assertEqual([name for name, row in rows.items() if row(long_message)], ["all", "lookup", "precise"])
        # A consolidation case counts in its own row only.
        stale = {"scenario_id": STALE, "class": "lookup"}
        self.assertEqual([name for name, row in rows.items() if row(stale)], ["consolidation"])
        # A case without a class is in no row.
        for row in rows.values():
            self.assertFalse(row({"scenario_id": "memory_small_talk"}))

    def test_the_crowding_row_holds_the_crowding_case_alone(self):
        rows = memory_gain.rows()
        crowding = {"scenario_id": memory_gain.CROWDING, "class": "synthesis"}
        self.assertEqual([name for name, row in rows.items() if row(crowding)], ["all", "synthesis", "crowding"])
        self.assertFalse(rows["crowding"]({"scenario_id": "memory_rule_fit", "class": "synthesis"}))
        # The plan runs it in memory-gain; its twin with recall runs only in memory-tools.
        self.assertIn(memory_gain.CROWDING, memory_gain.module("memory"))
        self.assertIn(f"{memory_gain.CROWDING}_recall", memory_gain.module("memory-tools"))

    def test_the_crowding_line_lists_each_run_and_counts_memory_runs_under_70(self):
        built = arms()
        built["memory-off"].append(scenario(memory_gain.CROWDING, "synthesis", [0, 0, 0], "off"))
        # Same average as [60, 80, 80], which meets no trigger; this one does.
        built["memory"].append(scenario(memory_gain.CROWDING, "synthesis", [60, 60, 100], "on"))
        code, report, text = self.run_main(built, self.fake_compare)
        self.assertEqual(code, 0, text)
        # The root bundle repeats each run: counted once.
        self.assertEqual(report[MODEL]["crowding_runs"], {"memory-off": [0, 0, 0], "memory": [60, 60, 100]})
        self.assertIn(f"- {memory_gain.CROWDING}, answer points per run: memory-off 0, 0, 0; "
                      "memory 60, 60, 100; under 70 on memory: 2 of 3", text)
        # No crowding run, no line.
        code, report, text = self.run_main(arms(), self.fake_compare)
        self.assertEqual(report[MODEL]["crowding_runs"], {})
        self.assertNotIn(memory_gain.CROWDING, text)

    @staticmethod
    def with_maxima(built):
        """The arms with each run's answer maximum; the synthesis case's answer is worth nothing."""
        maxima = {"memory_value_project": 100, "memory_precise_port": 80, "memory_precise_long_message": 60,
                  STALE: 100, REWORDED: 100, "memory_rule_fit": 0}
        for scenarios in built.values():
            for entry in scenarios:
                for index in range(3):
                    if entry["scenario_id"] in maxima:
                        measure(entry, index, "memory_answer_possible", maxima[entry["scenario_id"]])
                    if entry["scenario_id"] == "memory_rule_fit":
                        measure(entry, index, "memory_answer_points", 0)
        return built

    def test_each_row_reads_its_answer_points_as_a_percent_of_their_maximum(self):
        built = self.with_maxima(arms())
        code, report, text = self.run_main(built, self.counting_compare)
        self.assertEqual(code, 0, text)
        rows = report[MODEL]["rows"]
        percents = {row: {arm: None if value is None else round(value, 2)
                          for arm, value in rows[row]["percent"].items()} for row in rows}
        # Off: (20 + 20 + 0) of (100 + 80 + 60); on: (80 + 80 + 0) of the same.
        self.assertEqual(percents["lookup"], {"memory-off": 16.67, "memory": 66.67, "memory-consolidated": 66.67})
        self.assertEqual(percents["all"], percents["lookup"])
        # The precise port sits at its ceiling, 80 of 80: (80 + 0) of (80 + 60).
        self.assertEqual(percents["precise"], {"memory-off": 14.29, "memory": 57.14, "memory-consolidated": 57.14})
        self.assertEqual(percents["consolidation"], {"memory-off": 20.0, "memory": 80.0, "memory-consolidated": 80.0})
        # No possible points: no percent, not a division by zero. No crowding run either.
        for row in ("synthesis", "crowding"):
            self.assertEqual(percents[row], dict.fromkeys(built))
        self.assertIn("| Row | Tests | Off | Off % | On | On % | Gain | Quality | Cost change | Verdict "
                      "| Consolidated - on | Consolidated % | Quality | Verdict |", text)
        self.assertIn("| lookup | 1 | 1.0 | 16.7% | 2.0 | 66.7% | +1.0 | improved | +0% | better "
                      "| +1.0 | 66.7% | improved | better |", text)
        self.assertIn("| synthesis | 1 | 1.0 | - | 2.0 | - | +1.0 |", text)
        # Results from a runner before the measurement have no percent.
        _, report, text = self.run_main(arms(), self.counting_compare)
        self.assertEqual(report[MODEL]["rows"]["all"]["percent"], dict.fromkeys(arms()))
        self.assertIn("| all | 1 | 1.0 | - | 2.0 | - |", text)
        # Nor does an arm that mixes them with newer runs: one older memory run of a test.
        built = self.with_maxima(arms())
        run = built["memory"][0]["runs"][0]
        run["scenario_measurements"] = [m for m in run["scenario_measurements"]
                                        if m["id"] != "memory_answer_possible"]
        _, report, _ = self.run_main(built, self.counting_compare)
        self.assertEqual({arm: round(value, 2) if value else value
                          for arm, value in report[MODEL]["rows"]["lookup"]["percent"].items()},
                         {"memory-off": 16.67, "memory": None, "memory-consolidated": 66.67})
        self.assertAlmostEqual(report[MODEL]["rows"]["precise"]["percent"]["memory"], 400 / 7)

    @unittest.skipUnless(os.environ.get("HARNESS_E2E_BIN") or shutil.which("harness-e2e"), "needs the runner")
    def test_the_percents_read_the_runs_the_runner_compared(self):
        built = self.with_maxima(arms())
        # Full marks the runner leaves out: a memory-off run the provider failed,
        # and a test memory alone ran.
        project = built["memory-off"][0]
        project["runs"].append({**project["runs"][0], "attempt_id": "off-infra", "cause": "provider_infrastructure",
                                "technical": "invalid"})
        measure(project, 3, "memory_answer_points", 100)
        built["memory"].append(scenario("memory_only_on", "lookup", [100, 100, 100], "on"))
        for index in range(3):
            measure(built["memory"][-1], index, "memory_answer_possible", 100)
        code, report, text = self.run_main(built)
        self.assertEqual(code, 0, text)
        lookup = report[MODEL]["rows"]["lookup"]
        self.assertEqual(lookup["on_vs_off"]["quality"]["tests"], 3)
        # As without them: (20 + 20 + 0) of (100 + 80 + 60) off, (80 + 80 + 0) of the same on.
        self.assertEqual({arm: round(value, 2) for arm, value in lookup["percent"].items()},
                         {"memory-off": 16.67, "memory": 66.67, "memory-consolidated": 66.67})

    def test_a_model_without_its_memory_off_arm_has_no_gain(self):
        built = arms()
        del built["memory-off"]
        code, report, text = self.run_main(built, self.fake_compare)
        self.assertEqual(code, 1)
        self.assertIsNone(report[MODEL]["rows"]["all"]["on_vs_off"])
        self.assertIn("no quality figure for memory against memory-off", text)

    def test_an_off_arm_that_injected_fails_the_report(self):
        code, report, text = self.run_main(arms(off_tokens=7), self.fake_compare)
        self.assertEqual(code, 1)
        # The root bundle repeats each run: counted once.
        self.assertEqual(report[MODEL]["off_injected_tokens"], 7 * 21)
        self.assertIn("the memory-off arm injected 147 tokens: injection was not off", text)

    def test_the_consolidation_line_counts_the_compared_runs_that_consolidated(self):
        code, report, text = self.run_main(arms(), self.fake_compare)
        self.assertEqual(code, 0)
        # The six compared cases, three runs each: no small talk.
        self.assertEqual(report[MODEL]["consolidation"], {"runs": 18, "consolidated": 18, "superseded": 18,
                                                          "llm_calls": 0, "notes": 18})
        self.assertIn("consolidation ran in 18 of 18 runs, superseded 18 memories, 0 model calls, 18 notes", text)
        self.assertIn("the memory-off arm injected nothing", text)
        self.assertEqual(report[MODEL]["errors"], [])
        # The consolidation cases have a row and a line each.
        self.assertIsNotNone(report[MODEL]["rows"]["consolidation"]["consolidated_vs_on"])
        self.assertIn("| consolidation |", text)
        self.assertEqual(report[MODEL]["consolidation_cases"][STALE],
                         [{"superseded": 1, "semantic": 1, "notes": 1}] * 3)
        self.assertIn(f"- {REWORDED}, per consolidated run: superseded 1, 1, 1; semantic 1, 1, 1; notes 1, 1, 1",
                      text)
        # No run recorded its setup's ranking: no line.
        self.assertEqual(report[MODEL]["minilm"], {})
        self.assertNotIn("set up on MiniLM", text)

    def test_a_compared_run_that_never_consolidated_is_an_error(self):
        built = arms()
        unconsolidated = scenario("memory_rule_fit", "synthesis", [60, 60, 60], "cons")
        # A run whose setup failed has no measurements and is not counted.
        unconsolidated["runs"][2]["scenario_measurements"] = []
        built["memory-consolidated"][1] = unconsolidated
        code, report, text = self.run_main(built, self.fake_compare)
        self.assertEqual(code, 1)
        self.assertEqual(report[MODEL]["consolidation"]["runs"], 17)
        self.assertEqual(report[MODEL]["consolidation"]["consolidated"], 15)
        self.assertIn("2 memory-consolidated runs never consolidated", text)

    def test_a_local_arm_is_read_where_it_is(self):
        local_model = "anthropic/claude-haiku-5-5"
        with tempfile.TemporaryDirectory() as local:
            records = []
            for arm, scenarios in arms().items():
                write_arm(Path(local, arm), scenarios)
                records.append({"model": local_model, "arm": arm, "path": str(Path(local, arm))})
            # A results.json names its directory.
            records[0]["path"] = str(Path(local, records[0]["arm"], "campaign", "results.json"))
            records.append({"model": "other/model", "arm": "memory", "path": str(Path(local, "missing"))})
            code, report, text = self.run_main(arms(), self.fake_compare, records)
        self.assertEqual(report[local_model]["errors"], [])
        self.assertEqual(report[local_model]["consolidation"], report[MODEL]["consolidation"])
        self.assertEqual(report[local_model]["off_injected_tokens"], 0)
        self.assertIn(f"## {local_model}", text)
        self.assertEqual(report["other/model"]["errors"][0], f"memory: no results.json at {Path(local, 'missing')}")
        self.assertEqual(code, 1)

    def test_a_model_whose_arms_started_no_run_is_reported_and_fails(self):
        unmeasured = [{"model": "other/model", "arm": arm, "run_url": ""} for arm in ("memory", "memory-off")]
        code, report, text = self.run_main(arms(), self.fake_compare, unmeasured)
        self.assertEqual(code, 1)
        self.assertEqual(report[MODEL]["errors"], [])
        self.assertIn("memory-off: not measured: the arm started no run", report["other/model"]["errors"])
        self.assertIn("## other/model", text)

    def test_a_consolidated_arm_whose_runs_never_consolidated_fails(self):
        built = arms()
        built["memory-consolidated"] = arms()["memory"]
        code, report, text = self.run_main(built, self.fake_compare)
        self.assertEqual(code, 1)
        self.assertIn("no run consolidated: this arm is a second memory-on arm", text)
        self.assertIn("18 memory-consolidated runs never consolidated: memory-consolidated against memory "
                      "mixes them in", report[MODEL]["errors"])
        self.assertIn(f"{STALE}: no memory-consolidated run consolidated", report[MODEL]["errors"])
        self.assertIn(f"- {REWORDED}: no consolidated run", text)

    def test_a_consolidation_case_missing_from_the_consolidated_arm_fails(self):
        built = arms()
        built["memory-consolidated"] = [s for s in built["memory-consolidated"] if s["scenario_id"] != REWORDED]
        code, report, _ = self.run_main(built, self.fake_compare)
        self.assertEqual(code, 1)
        self.assertEqual(report[MODEL]["errors"], [f"{REWORDED}: no memory-consolidated run consolidated"])

    def test_a_consolidation_case_pass_that_superseded_nothing_fails(self):
        built = arms()
        stale = next(s for s in built["memory-consolidated"] if s["scenario_id"] == STALE)
        measure(stale, 1, "memory_consolidation_superseded", 0)
        code, report, text = self.run_main(built, self.fake_compare)
        self.assertEqual(code, 1)
        self.assertEqual(report[MODEL]["errors"], [f"{STALE}: 1 of 3 consolidated runs superseded nothing"])
        self.assertIn(f"- {STALE}, per consolidated run: superseded 1, 0, 1; semantic 1, 1, 1", text)

    def test_a_consolidation_case_pass_with_no_semantic_action_fails(self):
        built = arms()
        reworded = next(s for s in built["memory-consolidated"] if s["scenario_id"] == REWORDED)
        for index in (0, 2):
            measure(reworded, index, "memory_consolidation_semantic", 0)
        # A pass from a runner that predates the count took none either.
        stale = next(s for s in built["memory-consolidated"] if s["scenario_id"] == STALE)
        stale["runs"][0]["scenario_measurements"] = [
            m for m in stale["runs"][0]["scenario_measurements"] if m["id"] != "memory_consolidation_semantic"]
        code, report, _ = self.run_main(built, self.fake_compare)
        self.assertEqual(code, 1)
        self.assertEqual(report[MODEL]["errors"], [f"{STALE}: 1 of 3 consolidated runs took no semantic action",
                                                   f"{REWORDED}: 2 of 3 consolidated runs took no semantic action"])

    def test_a_consolidation_case_run_that_set_up_lexical_is_said_not_failed(self):
        built = arms()
        reworded = next(s for s in built["memory-consolidated"] if s["scenario_id"] == REWORDED)
        # MiniLM was still loading at run 0's setup: the judge had no vectors.
        measure(reworded, 0, "memory_consolidation_semantic", 0)
        measure(reworded, 0, "memory_setup_retrieval_minilm", 0)
        # Run 2 set up on MiniLM and still took no semantic action.
        measure(reworded, 2, "memory_consolidation_semantic", 0)
        measure(reworded, 2, "memory_setup_retrieval_minilm", 1)
        code, report, text = self.run_main(built, self.fake_compare)
        self.assertEqual(code, 1)
        self.assertEqual(report[MODEL]["errors"], [f"{REWORDED}: 1 of 3 consolidated runs took no semantic action"])
        self.assertIn(f"- {REWORDED}: 1 of 3 consolidated runs took no semantic action but set up lexical, "
                      "so not an error", text)
        # The lexical run alone fails nothing.
        measure(reworded, 2, "memory_consolidation_semantic", 1)
        code, report, _ = self.run_main(built, self.fake_compare)
        self.assertEqual((code, report[MODEL]["errors"]), (0, []))

    def test_the_facts_line_says_what_one_dense_message_kept_per_arm(self):
        _, report, text = self.run_main(arms(), self.fake_compare)
        self.assertEqual(report[MODEL]["facts"], {})
        self.assertNotIn("dense message", text)
        built = arms()
        for arm, kept in (("memory", (10, 9, 12)), ("memory-consolidated", (11, 8, 9))):
            long_message = next(s for s in built[arm] if s["scenario_id"] == "memory_precise_long_message")
            for index, survived in enumerate(kept):
                measure(long_message, index, "memory_facts_planted", 12)
                measure(long_message, index, "memory_facts_survived", survived)
                if arm == "memory":
                    measure(long_message, index, "memory_extraction_saturated", 1)
                else:
                    measure(long_message, index, "memory_facts_survived_consolidated", survived - 1)
        code, report, text = self.run_main(built, self.fake_compare)
        self.assertEqual(code, 0, text)
        # The root bundle repeats each run: counted once.
        self.assertEqual(report[MODEL]["facts"]["memory"],
                         {"runs": 3, "planted": 36, "survived": 31, "consolidated": None, "saturated": 3})
        self.assertNotIn("memory-off", report[MODEL]["facts"])
        # An older memory counts no saturated pieces: unknown, never 0.
        self.assertIn("- facts one dense message kept word for word: memory 31 of 36 in 3 runs, saturated "
                      "pieces 3; memory-consolidated 28 of 36 in 3 runs, 25 of 36 after consolidation, saturated "
                      "pieces unknown", text)
        # One run whose doctor did not answer makes the arm's count unknown, not a partial sum.
        run = next(s for s in built["memory"] if s["scenario_id"] == "memory_precise_long_message")["runs"][2]
        run["scenario_measurements"] = [m for m in run["scenario_measurements"]
                                        if m["id"] != "memory_extraction_saturated"]
        _, report, text = self.run_main(built, self.fake_compare)
        self.assertIsNone(report[MODEL]["facts"]["memory"]["saturated"])
        self.assertIn("memory 31 of 36 in 3 runs, saturated pieces unknown;", text)

    def test_the_minilm_line_counts_each_arms_setups_and_fails_nothing(self):
        built = arms()
        for arm, scenarios in built.items():
            for entry in scenarios:
                for index in range(3):
                    measure(entry, index, "memory_setup_retrieval_minilm", 1)
        # Two consolidated runs set up lexical; small talk has no class, so its run is not counted.
        measure(built["memory-consolidated"][0], 0, "memory_setup_retrieval_minilm", 0)
        measure(built["memory-consolidated"][3], 2, "memory_setup_retrieval_minilm", 0)
        measure(built["memory"][2], 0, "memory_setup_retrieval_minilm", 0)
        code, report, text = self.run_main(built, self.fake_compare)
        self.assertEqual(code, 0, text)
        self.assertEqual(report[MODEL]["errors"], [])
        self.assertEqual(report[MODEL]["minilm"]["memory-consolidated"], {"runs": 18, "minilm": 16})
        self.assertIn("- set up on MiniLM: 18 of 18 memory-off runs, 18 of 18 memory runs, "
                      "16 of 18 memory-consolidated runs", text)

    @unittest.skipUnless(os.environ.get("HARNESS_E2E_BIN") or shutil.which("harness-e2e"), "needs the runner")
    def test_the_lookup_gain_is_the_runners_delta(self):
        code, report, text = self.run_main(arms())
        self.assertEqual(code, 0, text)
        lookup = report[MODEL]["rows"]["lookup"]["on_vs_off"]
        # The long message gains nothing and counts; the consolidation cases
        # are in their own row: (60 + 60 + 0) / 3.
        self.assertEqual(lookup["quality"]["delta"], 40.0)
        self.assertEqual(lookup["quality"]["tests"], 3)
        with tempfile.TemporaryDirectory() as directory:
            sides = []
            for arm in ("memory-off", "memory"):
                write_arm(Path(directory, arm, "raw"), arms()[arm])
                memory_gain.split(Path(directory, arm, "raw"), memory_gain.rows()["lookup"],
                                  Path(directory, arm, "lookup"))
                sides.append(Path(directory, arm, "lookup"))
            self.assertEqual(lookup["quality"], memory_gain.compare(*sides)["quality"])
        # No class, no row: small talk is in none.
        self.assertEqual(report[MODEL]["rows"]["all"]["on_vs_off"]["quality"]["tests"], 4)
        # The same answers on both arms gain nothing, though memory's runs
        # also scored the rule injection (60 against 30).
        self.assertEqual(report[MODEL]["rows"]["synthesis"]["on_vs_off"]["quality"]["delta"], 0.0)

    @unittest.skipUnless(os.environ.get("HARNESS_E2E_BIN") or shutil.which("harness-e2e"), "needs the runner")
    def test_the_consolidation_cases_lift_only_their_own_row(self):
        built = arms()
        # Only a consolidated bank answers the consolidation cases well.
        for entry in built["memory-consolidated"]:
            if entry["scenario_id"] in (STALE, REWORDED):
                for index in range(3):
                    measure(entry, index, "memory_answer_points", 100)
        code, report, text = self.run_main(built)
        self.assertEqual(code, 0, text)
        rows = report[MODEL]["rows"]
        for name in ("all", "lookup"):
            self.assertEqual(rows[name]["consolidated_vs_on"]["quality"]["delta"], 0.0, name)
        self.assertEqual(rows["consolidation"]["consolidated_vs_on"]["quality"]["delta"], 20.0)
        self.assertEqual(rows["consolidation"]["consolidated_vs_on"]["quality"]["tests"], 2)


if __name__ == "__main__":
    unittest.main()
