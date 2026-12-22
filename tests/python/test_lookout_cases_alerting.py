"""The seeded cases of the alerting area, checked against the public contract alone."""
import importlib.util
import json
import re
import sys
import unittest
from datetime import datetime
from pathlib import Path
from unittest import mock

import yaml

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts/lookout"


def load(name):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    with mock.patch.object(sys, "path", [str(SCRIPTS), *sys.path]):
        spec.loader.exec_module(module)
    return module


KIT, AREA = load("lk_cases_kit"), load("lk_cases_alerting")
# What is there to be refused, by the function and the error type; the other two types show in the steps themselves.
AIMS = {("set_routing", "bad_request"): ("BAD_CONFIGS", "BAD_TEMPLATES"), ("post_alerts", "bad_request"): ("REJECTED",),
        ("list_alert_groups", "bad_request"): ("BAD_FILTERS", "BAD_RECEIVER_PATTERNS"),
        ("put_silence", "bad_request"): ("BAD_SILENCES",), ("render_notification", "template_error"): ("FAILING",)}
POOLS = ("MATCHERS", "OLD_MATCHERS", "GROUPINGS", "INTEGRATIONS", "REPOSTS", "FILTERS", "RECEIVER_PATTERNS", "FLAGS",
         "INHIBIT", "SILENCES", "ZONES", "HOURS", "SPANS", "BUILT_IN", "TEXTS", "FILES")


def draw(seed, dealer=KIT.Dealer):
    with mock.patch.object(KIT, "Dealer", dealer):
        return KIT.draw("alerting", AREA.THEMES, getattr(AREA, "SHAPE", KIT.whole), seed, AREA.COUNT[0])


def valid(schema, value):
    """Whether the value fits, by the keywords that the contract's requests of this area use."""
    kind = {"object": dict, "array": list, "string": str, "boolean": bool}[schema["type"]]
    if not isinstance(value, kind):
        return False
    if kind is dict:
        fields, more = schema.get("properties", {}), schema.get("additionalProperties", True)
        return (set(schema.get("required", ())) <= set(value)
                and all(re.search(schema.get("propertyNames", {}).get("pattern", ""), k) for k in value)
                and all(valid(fields[k], v) if k in fields else more and valid(more, v) for k, v in value.items()))
    if kind is list:
        return len(value) >= schema.get("minItems", 0) and all(valid(schema["items"], v) for v in value)
    if kind is str:
        return (schema.get("minLength", 0) <= len(value) <= schema.get("maxLength", len(value))
                and bool(re.search(schema.get("pattern", ""), value)))
    return True


def instants(value):
    """Every instant of a request, however deep it stands; ValueError for one that is not a real date and time."""
    if isinstance(value, dict):
        for key, v in value.items():
            if key in ("now", "startsAt", "endsAt"):
                yield datetime.fromisoformat(v.replace("Z", "+00:00"))
            else:
                yield from instants(v)
    elif isinstance(value, list):
        for v in value:
            yield from instants(v)


class LookoutCasesAlerting(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        contract = json.loads((SCRIPTS / "seed/contract/functions.json").read_text())
        cls.contract = {name: contract[name] for name in AREA.COMPARE}
        cls.cases = draw(1)

    def fits(self, step):
        payload = {**step["payload"], "space": "x"}
        if not valid(self.contract[step["function"]]["request"], payload):
            return False
        try:
            return bool(list(instants(payload)) or True)
        except ValueError:
            return False

    def test_a_seed_gives_its_own_cases_every_time(self):
        self.assertTrue(self.cases == draw(1))
        mine, others = ({KIT.whole(c["steps"]) for c in cases} for cases in (self.cases, draw(2)))
        self.assertEqual((len(mine), len(others)), (AREA.COUNT[0],) * 2)
        self.assertFalse(mine & others)

    def test_drawing_finishes_whatever_the_seed(self):
        for seed in range(3, 23):
            self.assertEqual(len(draw(seed)), AREA.COUNT[0])

    def test_enough_cases_are_for_the_ready_library(self):
        for cases in (self.cases, self.cases[:AREA.COUNT[1]]):
            self.assertGreaterEqual(sum(c["lib"] for c in cases), 0.3 * len(cases))

    def test_every_step_is_a_call_the_contract_takes_unless_a_theme_refuses_it(self):
        self.assertEqual({s["function"] for c in self.cases for s in c["steps"]}, set(self.contract))
        r = KIT.Dealer("fit")
        for theme, _ in AREA.THEMES:
            for _ in range(40):
                steps = theme(r)
                with self.subTest(theme=theme.__name__):
                    # `space` is the grader's, `page` calls another area.
                    self.assertTrue(all("space" not in s["payload"] and not s["payload"].get("page") is True
                                        for s in steps))
                    refused = [s["function"] for s in steps if not self.fits(s)]
                    self.assertEqual(sorted(refused), sorted(self.contract) if theme is AREA.refusals else [])
                    good = [s for s in steps if self.fits(s) and "now" in s["payload"]]
                    nows = [next(instants({"now": s["payload"]["now"]})) for s in good]
                    self.assertEqual(nows, sorted(nows))
                    # In the past of whoever runs them, so an answer that reads the real clock stays the same.
                    self.assertTrue(all(t.year == 1 or "2025-12" < t.isoformat() < "2026-12" for s in good
                                        for t in instants(s["payload"])))
                    self.assertNotRegex(json.dumps(steps), r"\{\{[^}]*\b(now|since)\b")

    def test_every_refusal_and_every_pool_is_drawn(self):
        listed = {(name[len("lookout::"):], e["type"]) for name, f in self.contract.items() for e in f["errors"]}
        seen = {(name[len("lookout::"):], "invalid_argument") for name in self.contract}  # by the test above
        for case in self.cases:
            routed = False
            for s in case["steps"]:
                routed = routed or s["function"] == "lookout::set_routing"
                if not routed and s["function"] in ("lookout::list_alert_groups", "lookout::dispatch_alerts"):
                    seen.add((s["function"][len("lookout::"):], "not_found"))
        self.assertEqual(seen | set(AIMS), listed)

        drawn = {}

        class Spy(KIT.Dealer):
            def deal(self, pool, n):
                items = super().deal(pool, n)
                drawn.setdefault(str(pool), []).extend(items)
                return items
        for seed in (1, 2):
            drawn.clear()
            draw(seed, Spy)
            pools = [getattr(AREA, name) for name in (*POOLS, *(p for names in AIMS.values() for p in names))]
            for pool in [*pools, *AREA.REFUSED]:
                self.assertEqual([item for item in pool if item not in drawn[str(pool)]], [])

    def test_the_configuration_text_is_the_one_meant(self):
        config = AREA.routing(AREA.tree(KIT.Dealer("yaml"), 3), {"group_by": ["größe", "rack id"]},
                              inhibit_rules=list(AREA.INHIBIT), **{"global": AREA.SHARED})
        self.assertEqual(yaml.safe_load(AREA.yaml(config)), config)

    def test_a_bad_receiver_leaves_the_routed_ones_defined(self):
        good = AREA.routing([{"receiver": "pager"}, {"receiver": "team.core"}])
        for path, value in AREA.BAD_CONFIGS:
            if path[:1] == ("receivers",):
                names = {item["name"] for item in yaml.safe_load(AREA.broken(good, path, value))["receivers"]}
                self.assertLessEqual({"ops", "pager", "team.core"}, names)

    def test_a_theme_puts_in_its_routes_what_it_is_about(self):
        def configs(theme):
            for _ in range(40):
                for s in theme(r):
                    if s["function"] == "lookout::set_routing" and "route:" in s["payload"].get("config", ""):
                        yield yaml.safe_load(s["payload"]["config"])

        def matchers(route):
            return route.get("matchers", []) + [m for child in route.get("routes", ()) for m in matchers(child)]
        r = KIT.Dealer("routes")
        one = re.compile(r"""\w+(=~|!~|!=|=)("[^"]*"|[^",{}]+)""")
        for theme in (AREA.stored, AREA.grouped, AREA.silenced, AREA.dispatched, AREA.refusals):
            for config in configs(theme):  # a hand-written parser reads these
                self.assertEqual([m for m in matchers(config["route"]) if not one.fullmatch(m) or "\\u" in m], [])
        for config in configs(AREA.grouped):
            first, second = config["route"]["routes"]
            self.assertEqual([first["routes"][0][k] for k in ("receiver", "group_by")],
                             [second[k] for k in ("receiver", "group_by")])
        for config in configs(AREA.intervals):  # no date keeps `now` from crossing the edges
            spans = {item["name"]: item["time_intervals"] for item in config["time_intervals"]}
            name, = config["route"]["routes"][0]["mute_time_intervals"]
            self.assertLessEqual({key for span in spans[name] for key in span}, {"times", "location"})


if __name__ == "__main__":
    unittest.main()
