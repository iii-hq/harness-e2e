"""The seeded cases and the stored public ones.

The last test reads the private store beside `LOOKOUT_RUBRIC=<private store>/rubric.json`, on the owner's machine only.
"""
import hashlib
import importlib.util
import json
import os
import re
import sys
import unittest
from collections import Counter
from datetime import datetime
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SEED = ROOT / "scripts/lookout/seed"
FIXTURES = ROOT / "tests/python/fixtures/lookout"
AREAS = ("metrics_query", "metrics_rules", "alerting", "logs", "anomaly", "dashboards", "incidents", "flows")


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/lookout/{name}.py")
    module = importlib.util.module_from_spec(spec)
    with mock.patch.object(sys, "path", [str(ROOT / "scripts/lookout"), *sys.path]):
        spec.loader.exec_module(module)
    return module


CASES = load("lk_cases")


def inputs(steps):
    return [{"function": s["function"], "payload": s["payload"]} for s in steps]


def digest(case):
    return hashlib.sha256(json.dumps(inputs(case["steps"]), sort_keys=True).encode()).hexdigest()


POOLS = {
    "metrics_query": ("SELECT", "AGGREGATE", "ARITHMETIC", "MATCH", "RATE", "OVER_TIME", "FUNCTIONS", "TYPES",
                      "SUBQUERY", "AT", "GROUP", "HISTOGRAM", "STALE", "BAD_SELECTORS", "BAD_QUERIES",
                      "FAILING_QUERIES", "BAD_TEXTS", "AGGREGATORS", "OVER"),
    "metrics_rules": ("RECORDS", "SECOND", "ANNOTATIONS")}


def undrawn(area, seed):
    """The templates of the area's pools that its hidden cases never draw."""
    drawn, deal = {}, CASES.Dealer.deal

    def spy(r, pool, n):
        items = deal(r, pool, n)
        drawn.setdefault(str(pool), []).extend(items)
        if isinstance(pool, range) and pool not in pools:  # the numbers of a theme's own list
            pools.append(pool)
        return items
    pools = [pool for name in POOLS[area] for pool in (CASES.TYPES if name == "TYPES" else [getattr(CASES, name)])]
    with mock.patch.object(CASES.Dealer, "deal", spy):
        CASES.generate(area, seed, CASES.COUNTS[area][0])
    return [item for pool in pools for item in pool if item not in drawn.get(str(pool), [])]


class LookoutCases(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.stored = json.loads((SEED / "tests/public/cases.json").read_text())
        cls.contract = json.loads((SEED / "contract/functions.json").read_text())

    def generate(self, area, seed, n=40):
        try:
            return CASES.generate(area, seed, n)
        except NotImplementedError as e:
            self.assertIn(area, str(e))
            self.skipTest(str(e))

    def test_generation_is_deterministic_per_seed(self):
        for area in AREAS:
            with self.subTest(area=area):
                cases = self.generate(area, 1)
                self.assertEqual(cases, self.generate(area, 1))
                self.assertNotEqual(cases, self.generate(area, 2))
                self.assertEqual([c["id"] for c in cases], [f"{area}-{n:04}" for n in range(1, 41)])
                # No two cases differ by their names and numbers alone.
                self.assertEqual(len({CASES.shape(c["steps"]) for c in cases}), 40)
        # The stored file is what seed 1 gives, whatever Python runs this.
        public, index = CASES.public_cases()
        # `assertTrue`, since a diff of two whole case files takes minutes.
        self.assertTrue([{**c, "steps": inputs(c["steps"])} for c in self.stored] == public, "run lk_cases.py again")
        # `lib` would tell an agent where a hand-written implementation is expected to fail.
        self.assertEqual({key for c in self.stored for key in c}, {"id", "steps"})
        self.assertEqual(list(index), [c["id"] for c in self.stored])

        sample = json.loads((FIXTURES / "public-index-sample.json").read_text())
        domains = json.loads((FIXTURES / "rubric-sample.json").read_text())["domains"].values()
        areas = [a for d in domains for a in d["areas"]]
        self.assertEqual(set(sample), {c["id"] for c in self.stored})
        self.assertEqual(set(sample.values()), set(areas))
        self.assertEqual(CASES.public_slice(self.stored, sample, areas), self.stored)
        cut = CASES.public_slice(self.stored, sample, areas[:2])
        kept = [c for c in self.stored if sample[c["id"]] in areas[:2]]
        self.assertEqual([c["steps"] for c in cut], [c["steps"] for c in kept])
        self.assertEqual([c["id"] for c in cut], [f"p{n:03}" for n in range(1, len(kept) + 1)])

    def test_public_and_hidden_seeds_share_no_case(self):
        public = {digest(c) for c in self.stored}
        self.assertEqual(len(public), len(self.stored))
        for area in AREAS:
            with self.subTest(area=area):
                hidden = self.generate(area, 2, 200)
                self.assertEqual({c["id"] for c in hidden} & {c["id"] for c in self.stored}, set())
                hashes = {digest(c) for c in hidden}
                self.assertEqual(len(hashes), 200)
                self.assertEqual(hashes & (public | {digest(c) for c in self.generate(area, 1)}), set())

    def test_a_theme_without_new_cases_is_an_error(self):
        def theme(r):
            return [CASES.step("eval_instant", query="up")]
        with mock.patch.dict(CASES.THEMES, {"metrics_query": ((theme, False),)}):
            with self.assertRaisesRegex(RuntimeError, "no new case after 1"):
                CASES.generate("metrics_query", 2, 2)

    def test_hidden_cases_draw_every_template(self):
        for area in POOLS:
            with self.subTest(area=area):
                self.assertEqual(undrawn(area, 2), [])

    def test_plain_queries_reach_the_lookback_edge(self):
        """Many ordinary cases ask at the instant a series drops out of the lookback, and 1 ms before."""
        edges, ask = Counter(), CASES.World.ask

        def spy(world, query, late=None):
            asked = ask(world, query, late)
            if world.ended:
                at = asked["payload"].get("time") or asked["payload"]["end"]
                at = datetime.fromisoformat(at.replace("Z", "+00:00"))
                edges[(at - world.t0).total_seconds() - world.ended * world.step - 300] += 1
            return asked
        with mock.patch.object(CASES.World, "ask", spy):
            CASES.generate("metrics_query", 2, 200)
        self.assertGreater(edges[0], 40)
        self.assertGreater(sum(n for edge, n in edges.items() if round(edge, 3) == -0.001), 15)

    def test_each_scored_area_has_library_only_cases(self):
        for area, share in (("metrics_query", 0.3), ("alerting", 0.3), ("logs", 0.3), ("anomaly", 1)):
            for seed, n in ((1, 20), (2, 200)):
                with self.subTest(area=area, n=n):
                    self.assertGreaterEqual(sum(c["lib"] for c in self.generate(area, seed, n)), share * n)
        with self.subTest(area="dashboards"):
            rendered = [c for c in self.generate("dashboards", 2)
                        if any(s["function"] == "lookout::render_panels" for s in c["steps"])]
            self.assertTrue(rendered)
            self.assertTrue(all(c["lib"] for c in rendered))

    def test_every_step_calls_a_contract_function(self):
        for area in AREAS:
            with self.subTest(area=area):
                for case in self.generate(area, 2, 200):
                    self.assertGreater(len(case["steps"]), 2)
                    for step in case["steps"]:
                        self.assertNotIn("space", step.get("payload", {}))
                        if step != {"grader": "restart"}:
                            self.assertIn(step["function"], self.contract)
        for step in (s for c in self.stored for s in c["steps"]):
            self.assertEqual(step["compare"], CASES.COMPARE[step["function"]])
            self.assertIn("expected", step)

    @unittest.skipUnless(os.environ.get("LOOKOUT_RUBRIC"), "LOOKOUT_RUBRIC is not set")
    def test_non_flow_cases_call_only_their_own_domain(self):
        rubric = Path(os.environ["LOOKOUT_RUBRIC"])
        owned = {a: set(d["functions"]) for d in json.loads(rubric.read_text())["domains"].values() for a in d["areas"]}
        index = json.loads((rubric.parent / "cases/public-index.json").read_text())
        self.assertEqual(list(index), [c["id"] for c in self.stored])
        cases = [(index[c["id"]], c) for c in self.stored]
        seed = int((rubric.parent / "hidden-seed.txt").read_text())
        for area, (hidden, public) in CASES.COUNTS.items():
            stored = json.loads((rubric.parent / f"cases/hidden/{area}.json").read_text())
            self.assertEqual((len(stored), list(index.values()).count(area)), (hidden, public))
            self.assertTrue(all(re.fullmatch(rf"{area}-\d{{4}}", c["id"]) for c in stored))
            self.assertEqual({digest(c) for c in stored} & {digest(c) for c in self.stored}, set())
            self.assertTrue([inputs(c["steps"]) for c in stored]
                            == [c["steps"] for c in CASES.generate(area, seed, hidden)], "run lk_cases.py again")
            self.assertEqual(undrawn(area, seed), [])
            cases += [(area, c) for c in stored]
        # Every way to reject a request that the contract names has a hidden case that grades it.
        graded = {(s["function"], s["expected"]["error"]["type"]) for area, c in cases if c["id"].startswith(area)
                  for s in c["steps"] if "error" in s.get("expected", {})}
        self.assertEqual(graded, {(f, e["type"]) for f in CASES.COMPARE for e in self.contract[f]["errors"]})
        for area, case in cases:
            if area != "flows":
                self.assertLessEqual({s.get("function") for s in case["steps"]}, owned[area], case["id"])
                self.assertTrue(all("expected" in s and "compare" in s for s in case["steps"]), case["id"])


if __name__ == "__main__":
    unittest.main()
