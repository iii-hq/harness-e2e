"""The seeded cases of the incidents area, checked against the public contract."""
import importlib.util
import json
import re
import sys
import unittest
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest import mock

try:
    from zoneinfo import ZoneInfo, ZoneInfoNotFoundError
    ZoneInfo("Europe/Berlin")
except ZoneInfoNotFoundError:
    ZoneInfo = None

ROOT = Path(__file__).resolve().parents[2]
CONTRACT = json.loads((ROOT / "scripts/lookout/seed/contract/functions.json").read_text())


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/lookout/{name}.py")
    module = importlib.util.module_from_spec(spec)
    with mock.patch.object(sys, "path", [str(ROOT / "scripts/lookout"), *sys.path]):
        spec.loader.exec_module(module)
    return module


KIT, AREA = load("lk_cases_kit"), load("lk_cases_incidents")
HIDDEN, PUBLIC = AREA.COUNT
KINDS = {"object": dict, "array": list, "string": str, "integer": int}


def generate(seed, n=HIDDEN):
    return KIT.draw("incidents", AREA.THEMES, getattr(AREA, "SHAPE", KIT.whole), seed, n)


def valid(schema, value):
    """Whether the value fits, by the keywords that the requests of this area use."""
    if not isinstance(value, KINDS[schema["type"]]) or value not in schema.get("enum", [value]):
        return False
    if isinstance(value, dict):
        fields = schema["properties"]
        return set(schema["required"]) <= set(value) <= set(fields) and all(valid(fields[k], v)
                                                                            for k, v in value.items())
    if isinstance(value, list):
        return len(value) >= schema.get("minItems", 0) and all(valid(schema["items"], v) for v in value)
    if isinstance(value, str):
        return len(value) >= schema.get("minLength", 0) and bool(re.search(schema.get("pattern", ""), value))
    return schema["minimum"] <= value <= schema["maximum"]


def instant(text):
    return datetime.fromisoformat(re.sub(r"\.\d+", "", text).replace("Z", "+00:00"))


def accepted(s):
    """Whether the contract takes the request of the step."""
    p = s["payload"]
    if not valid(CONTRACT[s["function"]]["request"], {**p, "space": "x"}):
        return False
    try:
        spans = [(instant(o["from"]), instant(o["until"])) for o in p.get("overrides", ())]
        instant(p.get("time", "2026-01-01T00:00:00Z"))
        datetime.fromisoformat(p.get("start", "2026-01-01T00:00"))
    except ValueError:
        return False
    return p.get("time_zone", "UTC") in AREA.ZONES and all(start < until for start, until in spans)


def aims(steps):
    """(function, the error type it should meet or None) of every step."""
    keys, rotations = {}, set()  # key -> [open, time of the last event] of each incident
    for s in steps:
        name, p, error = s["function"], s["payload"], None
        if not accepted(s):
            error = "invalid_argument"
        elif name == "lookout::ingest_event":
            known, at, fires = keys.setdefault(p["dedup_key"], []), instant(p["time"]), p["status"] == "firing"
            if not known or at >= known[-1][1]:
                if known and known[-1][0]:
                    known[-1][:] = fires, at
                elif fires:
                    known.append([True, at])
        elif name == "lookout::ack_incident":
            is_open = {f"{key}#{n}": state[0] for key, known in keys.items() for n, state in enumerate(known, 1)}
            error = {True: None, False: "already_resolved", None: "not_found"}[is_open.get(p["id"])]
        elif name == "lookout::set_rotation":
            rotations.add(p["rotation"])
        elif name == "lookout::who_is_on_call" and p["rotation"] not in rotations:
            error = "not_found"
        yield name, error


class LookoutCasesIncidents(unittest.TestCase):
    def test_the_seed_decides_the_cases(self):
        cases = generate(1)
        self.assertEqual(cases, generate(1))
        self.assertEqual([c["id"] for c in cases], [f"incidents-{n:04}" for n in range(1, HIDDEN + 1)])
        self.assertEqual(generate(1, PUBLIC), cases[:PUBLIC])
        for seed in range(2, 40):
            other = generate(seed)
            self.assertEqual(len(other), HIDDEN)
            self.assertFalse({KIT.whole(c["steps"]) for c in cases} & {KIT.whole(c["steps"]) for c in other})

    def test_no_case_needs_a_library(self):
        self.assertFalse(any(c["lib"] for c in generate(2)))

    def test_steps_call_this_area_alone(self):
        cases = generate(2) + generate(1, PUBLIC)
        for case in cases:
            self.assertGreater(len(case["steps"]), 2)
            for s in case["steps"]:
                self.assertEqual(set(s), {"function", "payload"})
                self.assertIn(s["function"], CONTRACT)
                self.assertNotIn("space", s["payload"])
        for some in (cases[:HIDDEN], cases[HIDDEN:]):
            self.assertEqual({s["function"] for c in some for s in c["steps"]}, set(AREA.COMPARE))

    def test_every_error_of_the_contract_is_aimed_at(self):
        met = {aim for c in generate(2) for aim in aims(c["steps"])}
        self.assertEqual(met, {(f, e) for f in AREA.COMPARE
                               for e in (None, *(e["type"] for e in CONTRACT[f]["errors"]))})

    def test_lists_tell_services_apart_by_letter_case(self):
        for seed in range(40):
            met = 0
            for case in generate(seed):
                fired = {s["payload"].get("service") for s in case["steps"] if s["payload"].get("status") == "firing"}
                met += any(s["function"] == "lookout::list_incidents" and set(s["payload"]) == {"service"}
                           and s["payload"]["service"].swapcase() in fired for s in case["steps"])
            self.assertGreater(met, 2, seed)

    def test_only_two_themes_send_bad_requests(self):
        bad = {theme.__name__: {sum(not accepted(s) for s in theme(KIT.Dealer(seed))) for seed in range(50)}
               for theme, _ in AREA.THEMES}
        self.assertEqual({name: n for name, n in bad.items() if n != {0}}, {"refusals": {10}, "replaced": {1}})

    def test_every_refused_change_breaks_its_request(self):
        """Each one alone, on a request that the contract takes."""
        good = {s["function"]: s["payload"] for theme in (AREA.acks, AREA.overrides)
                for s in theme(KIT.Dealer(1)) if accepted(s)}
        for name, change in (call for group in AREA.REFUSED for call in group):
            payload = {k: v for k, v in {**good[f"lookout::{name}"], **change}.items() if v is not None}
            self.assertFalse(accepted(KIT.step(name, **payload)), (name, change))

    def test_rotations_stay_where_zone_databases_agree(self):
        first, end = (datetime(year, 1, 1, tzinfo=timezone.utc) for year in (2025, 2028))
        for seed in range(2, 12):
            for case in generate(seed):
                hours = {}
                for s in filter(accepted, case["steps"]):
                    p = s["payload"]
                    if "start" in p:
                        hours[p["rotation"]] = p["shift_hours"]
                        self.assertGreaterEqual(p["start"], "2025-01-02")
                    if s["function"] == "lookout::who_is_on_call":
                        self.assertGreater(instant(p["time"]), first)
                        self.assertLess(instant(p["time"]) + timedelta(hours=hours.get(p["rotation"], 0)), end)

    @unittest.skipUnless(ZoneInfo, "this machine has no time zone database")
    def test_the_table_of_zones_is_right(self):
        for zone in AREA.ZONES:
            for n in range(3 * 365 * 96):
                local = datetime(2025, 1, 1) + timedelta(minutes=15 * n)
                real = local.replace(tzinfo=ZoneInfo(zone)).astimezone(timezone.utc).replace(tzinfo=None)
                if AREA.utc(zone, local) != real:
                    self.fail(f"{zone} {local}")

    def test_clock_changes_hold_a_handoff(self):
        for theme, forward in ((AREA.skipped, True), (AREA.doubled, False)):
            for seed in range(60):
                rota, *asked = theme(KIT.Dealer(seed))
                on = {AREA.handoff(rota, k) for k in range(1, 8)}
                times = {instant(s["payload"]["time"]).astimezone(timezone.utc).replace(tzinfo=None) for s in asked}
                offsets, changes = AREA.ZONES[rota["payload"]["time_zone"]]
                width = timedelta(minutes=abs(offsets[0] - offsets[1]))
                near = [t for t in on & times for at in changes
                        if (at <= t < at + width if forward else at - width <= t < at)]
                self.assertTrue(near, (theme.__name__, seed))


if __name__ == "__main__":
    unittest.main()
