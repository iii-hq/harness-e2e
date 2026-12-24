"""The committed C2 cut of the Lookout seed against the seed it was cut from, on public files alone."""
import json
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SEED = ROOT / "scripts/lookout/seed"
CUT = ROOT / "tests/fixtures/lookout-c2"
CONTRACT = "contract/functions.json"
CASES = "tests/public/cases.json"


def load(folder, name):
    return json.loads((folder / name).read_text(encoding="utf-8"))


class CommittedCutTests(unittest.TestCase):
    def test_the_task_is_the_seeds_with_the_levels_numbers(self):
        task = (SEED / "TASK.md").read_text(encoding="utf-8")
        self.assertIn("@MINUTES@", task)
        self.assertIn("@COUNT@", task)
        self.assertEqual((CUT / "TASK.md").read_text(encoding="utf-8"),
                         task.replace("@MINUTES@", "90").replace("@COUNT@", "11"))

    def test_the_contract_is_eleven_of_the_seeds_functions_in_its_order(self):
        seed, cut = load(SEED, CONTRACT), load(CUT, CONTRACT)
        self.assertEqual(len(cut), 11)
        self.assertEqual(list(cut.items()), [(name, entry) for name, entry in seed.items() if name in cut])

    def test_the_public_cases_are_the_seeds_in_its_order_renumbered(self):
        seed, cut = load(SEED, CASES), load(CUT, CASES)
        self.assertEqual([case["id"] for case in cut], [f"p{n:03}" for n in range(1, 33)])
        # Each is found after the one before it: the slice keeps the stored order.
        rest = iter([{**case, "id": None} for case in seed])
        for case in cut:
            self.assertIn({**case, "id": None}, rest, case["id"])

    def test_a_committed_case_calls_only_committed_functions(self):
        called = {step["function"] for case in load(CUT, CASES) for step in case["steps"]}
        self.assertLessEqual(called, set(load(CUT, CONTRACT)))


if __name__ == "__main__":
    unittest.main()
