"""The seeded cases and the stored public ones.

The last two tests read the private store beside `LOOKOUT_RUBRIC=<private store>/rubric.json`, on the owner's
machine only.
"""
import hashlib
import importlib.util
import json
import os
import re
import sys
import tempfile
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
    return [{key: s[key] for key in ("function", "payload", "grader") if key in s} for s in steps]


def digest(case):
    return hashlib.sha256(json.dumps(inputs(case["steps"]), sort_keys=True).encode()).hexdigest()


POOLS = {
    "metrics_query": ("SELECT", "AGGREGATE", "ARITHMETIC", "MATCH", "RATE", "OVER_TIME", "FUNCTIONS", "TYPES",
                      "SUBQUERY", "AT", "GROUP", "HISTOGRAM", "STALE", "BAD_SELECTORS", "BAD_QUERIES",
                      "FAILING_QUERIES", "BAD_TEXTS", "AGGREGATORS", "OVER"),
    "metrics_rules": ("RECORDS", "SECOND", "ANNOTATIONS"),
    "anomaly": ("KINDS", "EDGES", "THRESHOLDS", "WATCHED", "REFUSED")}
GROUPED = ("TYPES", "REFUSED")  # pools of pools


def undrawn(area, seed):
    """The templates of the area's pools that its hidden cases never draw."""
    drawn, deal = {}, CASES.Dealer.deal

    def spy(r, pool, n):
        items = deal(r, pool, n)
        drawn.setdefault(str(pool), []).extend(items)
        if isinstance(pool, range) and pool not in pools:  # the numbers of a theme's own list
            pools.append(pool)
        return items
    pools = [pool for name in POOLS[area]
             for pool in (getattr(CASES, name) if name in GROUPED else [getattr(CASES, name)])]
    with mock.patch.object(CASES.Dealer, "deal", spy):
        CASES.generate(area, seed, CASES.COUNTS[area][0])
    return [item for pool in pools for item in pool if item not in drawn.get(str(pool), [])]


def valid(schema, value):
    """Whether the value fits, by the keywords that the contract's requests of the anomaly area use."""
    number = isinstance(value, (int, float)) and not isinstance(value, bool)
    kinds = {"object": isinstance(value, dict), "array": isinstance(value, list), "string": isinstance(value, str),
             "boolean": isinstance(value, bool), "number": number, "integer": number and value == int(value)}
    if not kinds[schema.get("type", "object" if isinstance(value, dict) else "string")]:
        return False
    if "oneOf" in schema and sum(valid(s, value) for s in schema["oneOf"]) != 1:
        return False
    if "not" in schema and value == schema["not"]["const"]:
        return False
    if isinstance(value, dict):
        fields, more = schema.get("properties", {}), schema.get("additionalProperties", True)
        return (set(schema.get("required", ())) <= set(value)
                and all(valid(schema.get("propertyNames", {}), k) for k in value)
                and all(valid(fields[k], v) if k in fields else more if isinstance(more, bool) else valid(more, v)
                        for k, v in value.items()))
    if isinstance(value, list):
        return (schema.get("minItems", 0) <= len(value) <= schema.get("maxItems", len(value))
                and all(valid(schema["items"], v) for v in value))
    if isinstance(value, str):
        return len(value) >= schema.get("minLength", 0) and bool(re.search(schema.get("pattern", ""), value))
    return not number or schema.get("minimum", value) <= value <= schema.get("maximum", value)


def instant(text):
    return datetime.fromisoformat(text.replace("Z", "+00:00"))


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
                shape = CASES.SHAPES.get(area, CASES.shape)
                self.assertEqual(len({shape(c["steps"]) for c in cases}), 40)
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

    def test_the_restart_of_a_case_gets_no_compare(self):
        cases = [{"id": "flows-0001", "steps": [CASES.step("eval_instant", query="up"), {"grader": "restart"}]}]
        with tempfile.TemporaryDirectory() as tmp:
            oracle = Path(tmp, "run")
            oracle.write_text("#!/bin/sh\nexec cat\n")
            oracle.chmod(0o755)
            steps = CASES.expect(cases, tmp)[0]["steps"]
        self.assertEqual(steps[0]["compare"], CASES.COMPARE["lookout::eval_instant"])
        self.assertEqual(steps[1], {"grader": "restart"})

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
        for step in (s for c in self.stored for s in c["steps"] if "function" in s):
            self.assertEqual(step["compare"], CASES.COMPARE[step["function"]])
            self.assertIn("expected", step)

    def accepted(self, s):
        """Whether the contract takes the request of the step."""
        payload = {**s["payload"], "space": "x"}
        if not valid(self.contract[s["function"]]["request"], payload):
            return False
        try:
            for text in (payload.get("now"), payload.get("source", {}).get("start")):
                instant(text or "2026-01-01T00:00:00Z")
        except ValueError:
            return False
        return True

    def replay(self, case):
        """Each step's function, whether it is accepted, whether it compares a score, and the watches stored then."""
        watches, last = {}, None
        for s in case["steps"]:
            name, payload, good = s["function"].split("::")[1], s["payload"], self.accepted(s)
            scored = good and name == "score_windows"
            if good and name == "put_watch":
                watches[payload["id"]] = payload
            if good and name == "check_watches":
                now = instant(payload["now"])
                self.assertGreaterEqual(now, last or now, case["id"])
                last = now
                scored = any(len(w["source"].get("values", ())) >= 24
                             and (now - instant(w["source"]["start"])).total_seconds() >= 23 * w["step"]
                             for w in watches.values())
            yield name, good, scored, payload, list(watches.values())

    def test_anomaly_cases_rest_on_the_model(self):
        """A delivery that has everything right but the scores stays near half."""
        refused = []
        for case in self.generate("anomaly", 2, 200):
            steps = list(self.replay(case))
            self.assertGreaterEqual(2 * sum(scored for _, _, scored, _, _ in steps), len(steps), case["id"])
            self.assertLessEqual(sum(name == "describe_model" and good for name, good, *_ in steps), 1, case["id"])
            for limit in (p["threshold"] for name, good, _, p, _ in steps if good and name == "put_watch"):
                self.assertTrue(abs(limit) > 0.5 or -0.16 <= limit <= -0.14, case["id"])
            refused.append(sorted(name for name, good, *_ in steps if not good))
        self.assertEqual([names for names in refused if names][0],
                         ["check_watches", "describe_model", "put_watch", "score_windows"])
        self.assertEqual(len({tuple(names) for names in refused}), 2)  # one of each function, or none
        # The probes of the stop test: one case that checks watches, and two others that score windows.
        public = [{s["function"] for s in c["steps"]} for c in self.generate("anomaly", 1, CASES.COUNTS["anomaly"][1])]
        checks, scores = ({n for n, names in enumerate(public) if f"lookout::{f}" in names}
                          for f in ("check_watches", "score_windows"))
        self.assertTrue(any(len(scores - {n}) >= 2 for n in checks))

    def test_the_spike_of_an_instants_case_stands_out(self):
        for seed in range(200):
            put, *_, on, _ = CASES.instants(CASES.Dealer(seed))
            source = put["payload"]["source"]
            second, top = sorted(source["values"])[-2:]
            self.assertGreater(top, 2.9 * second, seed)
            passed = (instant(on["payload"]["now"]) - instant(source["start"])).total_seconds()
            self.assertEqual(passed, source["values"].index(top) * put["payload"]["step"], seed)

    def test_anomaly_watches_need_no_other_domain(self):
        queries = notified = 0
        for case in self.generate("anomaly", 2, 200):
            steps = list(self.replay(case))
            if any("query" in s["payload"].get("source", {}) for s in case["steps"]):
                queries += 1
                self.assertNotIn("check_watches", [name for name, *_ in steps], case["id"])
            for name, _, _, payload, watches in steps:
                if payload.get("notify") is True:
                    notified += 1
                    self.assertTrue(watches)
                    self.assertTrue(all(w["threshold"] < -0.5 for w in watches), case["id"])
        self.assertTrue(queries and notified)

    @unittest.skipUnless(os.environ.get("LOOKOUT_RUBRIC"), "LOOKOUT_RUBRIC is not set")
    def test_probes_are_public_cases_of_their_own_domain(self):
        rubric = Path(os.environ["LOOKOUT_RUBRIC"])
        domains = json.loads(rubric.read_text())["domains"]
        index = json.loads((rubric.parent / "cases/public-index.json").read_text())
        stored = {c["id"]: c for c in self.stored}
        for name, domain in domains.items():
            with self.subTest(domain=name):
                probe = domain["probe"]
                self.assertEqual((len(probe), len(set(probe))), (3, 3))
                for id in probe:
                    self.assertIn(index[id], domain["areas"])
                    self.assertLessEqual({s["function"] for s in stored[id]["steps"]}, set(domain["functions"]), id)
                steps = [s for id in probe for s in stored[id]["steps"]]
                self.assertEqual({s["function"] for s in steps}, set(domain["functions"]))
                for payload in (s["payload"] for s in steps):
                    self.assertFalse(payload.get("notify") is True or "query" in payload.get("source", {}))
                    self.assertFalse(payload.get("page") is True
                                     or any("query" in panel for panel in payload.get("panels", ())))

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
            if area in POOLS:  # an area with a module of its own has this test beside the module's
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
