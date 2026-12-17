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
        "scenario": "s", "behavior": "b", "model": "m", "cause": cause,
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
                              [run(BROKEN, cause="test_environment_incomplete")] * 3, [run(GOOD)] * 3)
        self.assertEqual(found["outcome"], "wrong_reason")
        self.assertEqual(found["bug"]["counted"], 0)

    def test_a_bug_the_runs_do_not_see_is_missed(self):
        found = lab.detection({"criteria": ["guard"]}, [run(GOOD)] * 3, [run(GOOD)] * 3)
        self.assertEqual(found["outcome"], "missed")

    def test_a_fixed_side_red_on_the_same_check_is_inconclusive(self):
        found = lab.detection({"criteria": ["guard"]}, [run(BROKEN)] * 3, [run(BROKEN)] * 3)
        self.assertEqual(found["outcome"], "inconclusive")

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

    def test_the_arms_share_one_baseline_per_scenario(self):
        catalog = json.loads((ROOT / "config" / "lab" / "historical-regressions.json").read_text())
        arms = lab.historical_arms(catalog, None)
        baselines = [arm for arm in arms if arm["id"].startswith("baseline--")]
        self.assertEqual(len(baselines), len({arm["id"] for arm in baselines}))
        self.assertTrue(all("HARNESS_LAB" not in (arm.get("env") or {}) for arm in baselines))
        self.assertEqual(sum(arm["id"].startswith("hist--") for arm in arms), len(catalog["entries"]))


if __name__ == "__main__":
    unittest.main()
