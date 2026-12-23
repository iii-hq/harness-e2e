"""The seeded cases of the flows area, checked against the public contract: the calls between domains, the restarts."""
import importlib.util
import json
import re
import sys
import unittest
from datetime import datetime
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
CONTRACT = json.loads((ROOT / "scripts/lookout/seed/contract/functions.json").read_text())


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/lookout/{name}.py")
    module = importlib.util.module_from_spec(spec)
    with mock.patch.object(sys, "path", [str(ROOT / "scripts/lookout"), *sys.path]):
        spec.loader.exec_module(module)
    return module


KIT, AREA = load("lk_cases_kit"), load("lk_cases_flows")
HIDDEN, PUBLIC = AREA.COUNT
KINDS = {"object": dict, "array": list, "string": str, "boolean": bool, "integer": int, "number": (int, float)}
CALLS = {"rules post", "watches post", "watches read", "dispatch pages", "panels read"}
# domain -> (a write, a read that shows it)
KEPT = {"metrics": ("write_samples", "eval_range render_panels run_rules check_watches"),
        "rules": ("load_rules", "run_rules"), "alerting": ("post_alerts", "list_alert_groups dispatch_alerts"),
        "routing": ("set_routing", "list_alert_groups dispatch_alerts"), "logs": ("push_lines", "search_lines"),
        "programs": ("set_pipeline", "push_lines"), "anomaly": ("put_watch", "check_watches"),
        "dashboards": ("save_view", "get_view render_panels"), "incidents": ("ingest_event", "list_incidents"),
        "rotations": ("set_rotation", "who_is_on_call")}


def draw(seed, n=HIDDEN):
    return KIT.draw("flows", AREA.THEMES, AREA.SHAPE, seed, n)


def valid(schema, value):
    """Whether the value fits, by the keywords that the contract's requests use."""
    if "oneOf" in schema:
        return sum(valid(s, value) for s in schema["oneOf"]) == 1
    if "const" in schema:
        return value == schema["const"]
    if isinstance(schema["type"], list):
        return any(valid({"type": kind}, value) for kind in schema["type"])
    if not isinstance(value, KINDS[schema["type"]]) or isinstance(value, bool) and schema["type"] != "boolean":
        return False
    if isinstance(value, dict):
        fields, more = schema.get("properties", {}), schema.get("additionalProperties", True)
        names = schema.get("propertyNames", {})
        return (set(schema.get("required", ())) <= set(value)
                and all(re.search(names.get("pattern", ""), k) for k in value)
                and names.get("not", {}).get("const") not in value
                and all(valid(fields[k], v) if k in fields else more is True or more and valid(more, v)
                        for k, v in value.items()))
    if isinstance(value, list):
        return (schema.get("minItems", 0) <= len(value) <= schema.get("maxItems", len(value))
                and all(valid(schema["items"], v) for v in value))
    if isinstance(value, str):
        return (schema.get("minLength", 0) <= len(value) <= schema.get("maxLength", len(value))
                and value in schema.get("enum", [value]) and bool(re.search(schema.get("pattern", ""), value)))
    return isinstance(value, bool) or schema.get("minimum", value) <= value <= schema.get("maximum", value)


def names(steps):
    return [s.get("function", "").replace("lookout::", "") for s in steps]


def crossing(steps):
    """The calls between domains that the steps ask for; a `post` counts where the case makes sure of an alert."""
    stored, views, met = {}, {}, set()
    for name, p in zip(names(steps), (s.get("payload", {}) for s in steps)):
        if name == "put_watch":
            stored[p["id"]] = p
        elif name == "save_view":
            views[p["id"]] = any("query" in panel for panel in p["panels"])
        elif name == "render_panels" and views[p["id"]]:
            met.add("panels read")
        elif name == "run_rules" and p.get("notify"):
            met.add("rules post")
        elif name == "check_watches":
            met |= {"watches read"} if any("query" in w["source"] for w in stored.values()) else set()
            # Every score is between -0.5 and 0.5.
            met |= {"watches post"} if p.get("notify") and any(w["threshold"] > 0.5 for w in stored.values()) else set()
        elif name == "dispatch_alerts" and p.get("page"):
            met.add("dispatch pages")
    return met


def instant(text):
    return datetime.fromisoformat(re.sub(r"\.\d+", "", text).replace("Z", "+00:00"))


class LookoutCasesFlows(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.cases = draw(2)
        cls.public = draw(1, PUBLIC)

    def test_the_seed_decides_the_cases(self):
        cases = draw(1)
        self.assertEqual(cases, draw(1))
        self.assertEqual(self.public, cases[:PUBLIC])
        self.assertEqual([c["id"] for c in cases], [f"flows-{n:04}" for n in range(1, HIDDEN + 1)])
        self.assertFalse(any(c["lib"] for c in cases))
        for seed in range(2, 30):
            other = draw(seed)
            self.assertEqual(len(other), HIDDEN)
            self.assertFalse({AREA.SHAPE(c["steps"]) for c in cases} & {AREA.SHAPE(c["steps"]) for c in other})

    def test_every_step_is_a_fair_call_or_the_restart(self):
        """No request of the area breaks the contract, and no instant is after the day the cases were written."""
        for case in [c for seed in range(1, 12) for c in draw(seed)]:
            self.assertGreater(len(case["steps"]), 2)
            for s in case["steps"]:
                if s == AREA.RESTART:
                    continue
                self.assertEqual(set(s), {"function", "payload"})
                self.assertNotIn("space", s["payload"])
                self.assertTrue(valid(CONTRACT[s["function"]]["request"], {**s["payload"], "space": "x"}), s)
                for text in re.findall(r"\d{4}-\d\d-\d\dT[\d:.]+(?:Z|[+-]\d\d:\d\d)", json.dumps(
                        [panel.get("query") for panel in s["payload"].get("panels", ())] or s["payload"])):
                    self.assertTrue("2025-12" < text < "2026-12-20", text)
                    instant(text)

    def test_the_check_of_requests_refuses(self):
        good = {"space": "x", "id": "w", "source": {"query": "up"}, "step": 60, "threshold": 0.6}
        schema = CONTRACT["lookout::put_watch"]["request"]
        self.assertTrue(valid(schema, good))
        for change in ({"step": 0}, {"step": True}, {"id": "a b"}, {"source": {"query": "up", "values": [1]}},
                       {"labels": {"alertname": "x"}}, {"labels": {"a": ""}}, {"every": 1}, {"threshold": "1"}):
            self.assertFalse(valid(schema, {**good, **change}), change)

    def test_restarts_are_few(self):
        for seed in range(1, 30):
            counts = [c["steps"].count(AREA.RESTART) for c in draw(seed)]
            self.assertLessEqual(max(counts), 1)
            self.assertLessEqual(sum(counts), HIDDEN // 2)
            self.assertGreater(sum(counts), 0)
        for case in self.cases:
            if AREA.RESTART in case["steps"]:
                self.assertNotIn(case["steps"].index(AREA.RESTART), (0, len(case["steps"]) - 1))

    def test_every_call_between_domains_is_reached(self):
        for cases in (self.cases, self.public):
            self.assertEqual(set().union(*(crossing(c["steps"]) for c in cases)), CALLS)

    def test_a_call_nobody_asked_for_shows(self):
        """A step without its flag, and the list that would hold what it sent, before a step with the flag sends."""
        shown = set()
        for steps in (c["steps"] for c in self.cases):
            called = names(steps)
            for source, flag, read in (("run_rules", "notify", "list_alert_groups"),
                                       ("check_watches", "notify", "list_alert_groups"),
                                       ("dispatch_alerts", "page", "list_incidents")):
                for i, s in enumerate(steps):
                    if called[i] == source and not s["payload"].get(flag, False) and read in called[i:]:
                        if not any(p.get("payload", {}).get(flag) for p in steps[i:i + called[i:].index(read)]):
                            shown.add(source)
        self.assertEqual(shown, {"run_rules", "check_watches", "dispatch_alerts"})

    def test_the_first_of_several_series_would_fill_a_window(self):
        seen = 0
        for steps in (c["steps"] for c in self.cases):
            asked = {s["payload"]["source"].get("query") for s in steps if s.get("function") == "lookout::put_watch"}
            text = "".join(s["payload"]["text"] for s in steps if s.get("function") == "lookout::write_samples")
            series = [(name, tuple(sorted(re.findall(r'(\w+)="([^"]*)"', labels))))
                      for name, labels in re.findall(r"^(\w+)\{(.*?)\}", text, re.MULTILINE)]
            if len(set(series)) > 1 and asked & {name for name, _ in series}:
                seen += 1
                self.assertEqual(series.count(min(series)), 24)
        self.assertGreater(seen, 0)

    def test_a_chain_of_three_domains(self):
        for source, calls in (("run_rules", "rules post"), ("check_watches", "watches post")):
            chains = 0
            for steps in (c["steps"] for c in self.cases):
                called = names(steps)
                if {calls, "dispatch pages"} <= crossing(steps) and "list_incidents" in called:
                    chains += called.index(source) < called.index("dispatch_alerts") < len(called) - 1 - \
                        called[::-1].index("list_incidents")
            self.assertGreater(chains, 1, source)

    def test_every_domain_keeps_a_write_over_a_restart(self):
        kept = set()
        for steps in (c["steps"] for c in self.cases if AREA.RESTART in c["steps"]):
            cut = steps.index(AREA.RESTART)
            before, after = names(steps[:cut]), names(steps[cut + 1:])
            kept |= {domain for domain, (write, reads) in KEPT.items()
                     if write in before and set(reads.split()) & set(after)}
        self.assertEqual(kept, set(KEPT))

    def test_the_public_cases_show_the_area(self):
        self.assertEqual(sum(AREA.RESTART in c["steps"] for c in self.public), 1)

    def test_no_instant_goes_back(self):
        for case in [c for seed in range(1, 12) for c in draw(seed)]:
            last = instant("2025-01-01T00:00:00Z")
            for name, s in zip(names(case["steps"]), case["steps"]):
                p = s.get("payload", {})
                text = p.get("now") or p.get("time") if name != "who_is_on_call" else None
                if text:
                    self.assertGreaterEqual(instant(text), last, (case["id"], name))
                    last = max(last, instant(text))


if __name__ == "__main__":
    unittest.main()
