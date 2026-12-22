"""The case generator of the area dashboards, on its own: it needs no other area's module and no private store."""
import importlib.util
import json
import re
import sys
import unittest
from datetime import datetime
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/lookout/{name}.py")
    module = importlib.util.module_from_spec(spec)
    with mock.patch.object(sys, "path", [str(ROOT / "scripts/lookout"), *sys.path]):
        spec.loader.exec_module(module)
    return module


KIT, AREA = load("lk_cases_kit"), load("lk_cases_dashboards")


def draw(seed, n=AREA.COUNT[0]):
    return KIT.draw("dashboards", AREA.THEMES, KIT.whole, seed, n)


def valid(schema, value):
    """Whether the value fits, by the keywords that the contract's requests of this area use."""
    kinds = {"object": isinstance(value, dict), "array": isinstance(value, list), "string": isinstance(value, str),
             "integer": isinstance(value, int) and not isinstance(value, bool)}
    if not kinds[schema["type"]]:
        return False
    if isinstance(value, dict):
        fields = schema.get("properties", {})
        return (set(schema.get("required", ())) <= set(value)
                and (schema.get("additionalProperties", True) or set(value) <= set(fields))
                and all(valid(fields[k], v) for k, v in value.items() if k in fields))
    if isinstance(value, list):
        return all(valid(schema["items"], v) for v in value)
    if isinstance(value, str):
        return bool(re.search(schema.get("pattern", ""), value))
    return value >= schema.get("minimum", value)


def real(text):
    """Whether the instant is on the calendar; 3.9 reads three decimals, not one."""
    try:
        return bool(datetime.fromisoformat(re.sub(r"\.\d+", "", text).replace("Z", "+00:00")))
    except ValueError:
        return False


def objects(value):
    if isinstance(value, dict):
        yield value
    for item in value.values() if isinstance(value, dict) else value if isinstance(value, list) else ():
        yield from objects(item)


class LookoutDashboardsCases(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.contract = json.loads((ROOT / "scripts/lookout/seed/contract/functions.json").read_text())
        cls.cases = [case for seed in (1, 2, 3) for case in draw(seed)]

    def outcome(self, s, views):
        """The error type that the request aims at, or None; keeps the panels of an accepted view."""
        payload, name = s["payload"], s["function"]
        if not valid(self.contract[name]["request"], {**payload, "space": "x"}):
            return "invalid_argument"
        if name == "lookout::save_view":
            queries = [p["query"] for p in payload["panels"] if "query" in p]
            if not all(real(q[end]) for q in queries for end in ("start", "end")):
                return "invalid_argument"
            views[payload["id"]] = payload["panels"]
            return None
        return None if payload["id"] in views else "not_found"

    def test_a_seed_gives_its_own_cases(self):
        self.assertTrue(draw(1) == draw(1))
        self.assertEqual({KIT.whole(c["steps"]) for c in draw(1)} & {KIT.whole(c["steps"]) for c in draw(2)}, set())
        for seed in range(20):
            self.assertEqual(len(draw(seed)), AREA.COUNT[0])
        self.assertEqual(len(draw(2, 200)), 200)

    def test_rendering_cases_are_for_the_library(self):
        renders = [any(s["function"] == "lookout::render_panels" for s in c["steps"]) for c in self.cases]
        self.assertEqual(renders, [c["lib"] for c in self.cases])
        self.assertGreater(sum(renders), 0.8 * len(renders))

    def test_steps_call_the_area_and_aim_at_every_error(self):
        aimed = set()
        for n, case in enumerate(self.cases):
            views, errors = {}, []
            self.assertGreater(len(case["steps"]), 2)
            for s in case["steps"]:
                self.assertNotIn("space", s["payload"])
                self.assertIn(s["function"], self.contract)
                error = self.outcome(s, views)
                errors += [error] if error else []
                aimed.add((s["function"], error))
            self.assertLessEqual(len(errors), 6 if not case["lib"] else 1, (n, errors))
        self.assertEqual({s["function"] for c in self.cases for s in c["steps"]}, set(AREA.COMPARE))
        self.assertEqual({(f, error) for f, error in aimed if error},
                         {(f, e["type"]) for f in AREA.COMPARE for e in self.contract[f]["errors"]})

    def test_only_the_error_themes_break_the_contract(self):
        for theme, _ in AREA.THEMES[:4]:
            for seed in range(20):
                views = {}
                self.assertEqual([self.outcome(s, views) for s in theme(KIT.Dealer(seed))], [None] * 6)

    def test_bad_requests_are_bad(self):
        r = KIT.Dealer(1)
        good = [AREA.save(r, "main", [{"spec": {}, "query": AREA.query(r)}]), KIT.step("get_view", id="main")]
        self.assertEqual([self.outcome(s, {"main": []}) for s in good], [None, None])
        bad = [AREA.save(r, "main", [], change) for change in AREA.BAD_VIEWS]
        bad += [AREA.save(r, "main", [{"spec": {}, "query": {**AREA.query(r), **change}}])
                for change in AREA.BAD_QUERIES]
        bad += [KIT.step(f, **payload) for f in ("get_view", "render_panels") for payload in AREA.BAD_IDS]
        for s in bad:
            self.assertEqual(self.outcome(s, {"main": []}), "invalid_argument", s)

    def test_a_rendered_view_reads_no_other_area(self):
        """A panel with a query makes the render call another function."""
        queries = 0
        for case in self.cases:
            asked = any("query" in p for s in case["steps"] if s["function"] == "lookout::save_view"
                        for p in s["payload"]["panels"] or () if isinstance(p, dict))
            queries += asked
            self.assertFalse(asked and case["lib"], case["id"])
        self.assertTrue(queries)

    def test_specifications_do_not_rest_on_key_order(self):
        for case in self.cases:
            for made in objects([s["payload"] for s in case["steps"]]):
                self.assertFalse([k for k in made if re.fullmatch(r"-?\d+", k)], case["id"])
                parse = made.get("parse")
                self.assertLessEqual(len(parse) if isinstance(parse, dict) else 0, 1, case["id"])

    def test_the_hidden_cases_hold_every_template(self):
        """What a theme draws and drops, or only stores, is not rendered."""
        made, spec = [], AREA.spec

        def spy(s, template):
            made.append((template, spec(s, template)))
            return made[-1][1]
        with mock.patch.object(AREA, "spec", spy):
            cases = draw(2)
        held = {id(o) for o in objects([s["payload"] for c in cases if c["lib"] for s in c["steps"]])}
        kept = [template for template, result in made if id(result) in held]
        for name in ("CHARTS", "DERIVED", "COMPOSED", "SELECTIONS", "FAULTY"):
            self.assertEqual([n for n, t in enumerate(getattr(AREA, name)) if t not in kept], [], name)

    def test_the_hidden_cases_hold_every_bad_request(self):
        steps = [s for c in draw(2) for s in c["steps"]]
        saves = [s["payload"] for s in steps if s["function"] == "lookout::save_view"]
        reads = [s["payload"] for s in steps if s["function"] != "lookout::save_view"]
        queries = [o["query"] for o in objects(saves) if isinstance(o.get("query"), dict)]
        for pool, sent in ((AREA.BAD_VIEWS, saves), (AREA.BAD_QUERIES, queries), (AREA.BAD_IDS, reads),
                           ([{"query": text} for text in AREA.QUERIES], queries)):
            self.assertEqual([bad for bad in pool if not any(bad.items() <= s.items() for s in sent)], [])

    def test_a_width_is_one_the_compiler_can_count_with(self):
        """Any other word makes a size that is not a number, which has no place in JSON."""
        for case in self.cases:
            for made in objects([s["payload"] for s in case["steps"]]):
                width = made.get("width")
                self.assertTrue(not isinstance(width, str) or width == "container", case["id"])


if __name__ == "__main__":
    unittest.main()
