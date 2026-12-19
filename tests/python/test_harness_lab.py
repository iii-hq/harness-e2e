"""The Harness Lab's readings (scripts/harness_lab.py): what counts as a bug
or mutation caught for the right reason, and the catalogs it reads."""

import json
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

import harness_lab as lab  # noqa: E402


def run(criteria: dict, completed: bool = True, cause: str = "evaluated", **metrics) -> dict:
    """One flattened run: criteria maps id -> (awarded, possible)."""
    return {
        "scenario": "s", "attempt": metrics.get("attempt"), "behavior": "b", "model": "m", "cause": cause,
        "counted": cause in lab.COUNTED, "completed": completed,
        "score": sum(a for a, _ in criteria.values()), "cost_usd": metrics.get("cost_usd", 0.01),
        "wall_s": 10.0, "tokens": 100, "turns": 2,
        **{key: metrics.get(key) for key in lab.EXPERIENCE},
        "criteria": {cid: {"awarded": a, "possible": p, "gate": False, "reason": ""}
                     for cid, (a, p) in criteria.items()},
    }


GOOD = {"guard": (60, 60), "polish": (40, 40)}
BROKEN = {"guard": (0, 60), "polish": (40, 40)}
ELSEWHERE = {"guard": (60, 60), "polish": (0, 40)}


class DetectionTest(unittest.TestCase):
    def test_a_bug_that_breaks_its_check_is_detected(self):
        found = lab.detection({"criteria": ["guard"]}, [run(BROKEN, False)] * 3, [run(GOOD)] * 3)
        self.assertEqual(found["outcome"], "detected")
        self.assertEqual(found["bug"]["criteria_lost"], {"guard": 3})
        self.assertEqual(found["bug"]["gate_failed"], 3)

    def test_a_failure_on_another_check_is_the_wrong_reason(self):
        found = lab.detection({"criteria": ["guard"]}, [run(ELSEWHERE)] * 3, [run(GOOD)] * 3)
        self.assertEqual(found["outcome"], "wrong_reason")

    def test_runs_lost_to_the_environment_never_count_as_caught(self):
        found = lab.detection({"criteria": ["guard"]},
                              [run(GOOD, cause="provider_infrastructure")] * 3, [run(GOOD)] * 3)
        self.assertEqual(found["outcome"], "wrong_reason")
        self.assertEqual(found["bug"]["counted"], 0)

    def test_red_on_the_check_but_put_on_the_model_is_the_wrong_reason(self):
        bug = [run(BROKEN, attempt=f"a{i}") for i in range(3)]
        on_model = {f"a{i}": {"component": "model", "confidence": "medium", "reason": ""} for i in range(3)}
        found = lab.detection({"criteria": ["guard"]}, bug, [run(GOOD)] * 3, on_model)
        self.assertEqual(found["outcome"], "wrong_reason")
        self.assertEqual(found["outcome_by_criteria"], "detected")
        self.assertEqual(found["attribution"]["red_runs_by_component"], {"model": 3})
        on_product = {key: {**value, "component": "product"} for key, value in on_model.items()}
        self.assertEqual(lab.detection({"criteria": ["guard"]}, bug, [run(GOOD)] * 3, on_product)["outcome"],
                         "detected")
        # a low-confidence guess or an undetermined reading does not outweigh the red check
        guess = {key: {**value, "confidence": "low"} for key, value in on_model.items()}
        self.assertEqual(lab.detection({"criteria": ["guard"]}, bug, [run(GOOD)] * 3, guess)["outcome"], "detected")

    def test_a_model_free_check_is_not_outweighed_by_the_model(self):
        bug = [run(BROKEN, attempt=f"a{i}") for i in range(3)]
        on_model = {f"a{i}": {"component": "model", "confidence": "medium", "reason": ""} for i in range(3)}
        entry = {"criteria": ["guard"], "model_free": True}
        self.assertEqual(lab.detection(entry, bug, [run(GOOD)] * 3, on_model)["outcome"], "detected")
        # the provider or the infrastructure still can
        on_provider = {key: {**value, "component": "provider"} for key, value in on_model.items()}
        self.assertEqual(lab.detection(entry, bug, [run(GOOD)] * 3, on_provider)["outcome"], "wrong_reason")

    def test_a_defect_seen_but_blamed_on_the_environment_is_excluded(self):
        found = lab.detection({"criteria": ["guard"]},
                              [run(BROKEN, cause="evaluation_environment")] * 3, [run(GOOD)] * 3)
        self.assertEqual(found["outcome"], "excluded")

    def test_a_bug_the_runs_do_not_see_is_missed(self):
        found = lab.detection({"criteria": ["guard"]}, [run(GOOD)] * 3, [run(GOOD)] * 3)
        self.assertEqual(found["outcome"], "missed")

    def test_a_fixed_side_red_on_the_same_check_is_inconclusive(self):
        found = lab.detection({"criteria": ["guard"]}, [run(BROKEN)] * 3, [run(BROKEN)] * 3)
        self.assertEqual(found["outcome"], "inconclusive")

    def test_a_named_check_the_fixed_side_loses_is_set_aside(self):
        found = lab.detection({"criteria": ["polish", "guard"]}, [run(BROKEN)] * 3, [run(ELSEWHERE)] * 3)
        self.assertEqual(found["checked_criteria"], ["guard"])
        self.assertEqual(found["reference_red_criteria"], ["polish"])
        self.assertEqual(found["outcome"], "detected")

    def test_without_named_checks_the_ones_the_fixed_side_keeps_decide(self):
        flaky = {"guard": (60, 60), "polish": (0, 40)}
        found = lab.detection({"criteria": []}, [run(BROKEN)] * 3, [run(GOOD), run(GOOD), run(flaky)])
        self.assertEqual(found["checked_criteria"], ["guard", "polish"])
        self.assertEqual(found["outcome"], "detected")
        self.assertEqual(found["reason"], "unnamed")


class MetricTest(unittest.TestCase):
    def test_a_clear_large_rise_is_caught(self):
        slow = [run(GOOD, first_useful_response_ms=v) for v in (31000, 33000, 32000)]
        fast = [run(GOOD, first_useful_response_ms=v) for v in (2000, 3000, 2500)]
        caught, reading = lab.metric_caught(
            {"metric": "first_useful_response_ms", "direction": "up", "min_change": 0.5}, slow, fast)
        self.assertTrue(caught)
        self.assertGreater(reading["relative"], 5)

    def test_a_small_rise_is_not_caught(self):
        a = [run(GOOD, cost_usd=v) for v in (0.010, 0.011, 0.012)]
        b = [run(GOOD, cost_usd=v) for v in (0.010, 0.010, 0.011)]
        caught, _ = lab.metric_caught({"metric": "cost_usd", "direction": "up", "min_change": 0.2}, a, b)
        self.assertFalse(caught)


def scenario_runs(scenario: str, done: int, total: int, cost: float = 0.01) -> list[dict]:
    rows = []
    for i in range(total):
        row = run(GOOD if i < done else BROKEN, completed=i < done, cost_usd=cost)
        row["scenario"] = scenario
        rows.append(row)
    return rows


class MatrixTest(unittest.TestCase):
    def test_pareto_keeps_only_undominated_points(self):
        points = [{"id": "cheap", "completion": 0.8, "cost_usd": 0.01, "wall_s": 10},
                  {"id": "best", "completion": 1.0, "cost_usd": 0.05, "wall_s": 10},
                  {"id": "worse", "completion": 0.8, "cost_usd": 0.05, "wall_s": 20},
                  {"id": "unpriced", "completion": 1.0, "cost_usd": None, "wall_s": 1}]
        self.assertEqual(lab.pareto(points), {"cheap", "best"})

    def test_effect_reads_percentage_points_on_shared_scenarios(self):
        full = scenario_runs("a", 4, 4) + scenario_runs("b", 4, 4)
        off = scenario_runs("a", 2, 4, cost=0.02) + scenario_runs("c", 4, 4)
        found = lab.effect(full, off)
        self.assertEqual(found["scenarios"], ["a"])
        self.assertEqual(found["completion_pp"]["value"], -50.0)
        self.assertAlmostEqual(found["cost_relative"]["value"], 1.0)

    def test_interaction_is_the_difference_of_differences(self):
        on_on, off_a = scenario_runs("a", 9, 10), scenario_runs("a", 6, 10)
        off_b, off_off = scenario_runs("a", 7, 10), scenario_runs("a", 7, 10)
        value = (lab.completion(on_on) - lab.completion(off_a)) - (lab.completion(off_b) - lab.completion(off_off))
        self.assertAlmostEqual(value, 0.3)

    def test_ablation_configs_switch_off_pairs_together(self):
        catalog = json.loads((ROOT / "config" / "lab" / "ablation.json").read_text())
        configs = {c["id"]: c for c in lab.ablation_configs(catalog)}
        self.assertEqual(configs["full"]["switches"], [])
        self.assertEqual(configs["no_memory+no_compaction"]["switches"], ["no_memory", "no_compaction"])

    def test_every_lift_cell_has_a_minimal_reference(self):
        catalog = json.loads((ROOT / "config" / "lab" / "lift.json").read_text())
        cells = lab.lift_cells(catalog)
        for cell in cells:
            self.assertTrue(any(c["model"] == cell["model"] and c["budget"] == cell["budget"]
                                and c["profile"] == "minimal" for c in cells), cell["arm"])
            if cell["profile"] == "minimal":
                self.assertTrue(cell["spec"]["harness"].get("lab"), "minimal needs the lab build")


class StatisticsTest(unittest.TestCase):
    def test_wilson_bounds(self):
        self.assertEqual(lab.wilson(0, 0), None)
        low, high = lab.wilson(9, 10)
        self.assertTrue(0.55 < low < 0.6 and 0.98 < high <= 1.0)


class CatalogTest(unittest.TestCase):
    def test_every_switch_of_the_catalogs_exists_in_the_lab_patch(self):
        patch = (ROOT / "config" / "lab" / "harness-lab.patch").read_text()
        for name in ("historical-regressions", "mutations"):
            catalog = json.loads((ROOT / "config" / "lab" / f"{name}.json").read_text())
            for entry in catalog["entries"]:
                self.assertIn(f'lab::on("{entry["id"]}")', patch, f"{name}: {entry['id']}")
        for switch in [c["switch"] for c in json.loads((ROOT / "config" / "lab" / "ablation.json").read_text())["components"]]:
            self.assertIn(f'lab::on("{switch}")', patch, switch)

    def test_the_arms_share_one_baseline_per_scenario(self):
        catalog = json.loads((ROOT / "config" / "lab" / "historical-regressions.json").read_text())
        arms = lab.historical_arms(catalog, None)
        baselines = [arm for arm in arms if arm["id"].startswith("baseline--")]
        self.assertEqual(len(baselines), len({arm["id"] for arm in baselines}))
        self.assertTrue(all("HARNESS_LAB" not in (arm.get("env") or {}) for arm in baselines))
        self.assertEqual(sum(arm["id"].startswith("hist--") for arm in arms), len(catalog["entries"]))


if __name__ == "__main__":
    unittest.main()
