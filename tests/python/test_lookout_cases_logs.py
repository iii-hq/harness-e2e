"""The generator of the logs area alone: `lk_cases` also loads the modules of the other areas."""
import importlib.util
import json
import re
import sys
import unittest
from datetime import datetime
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts/lookout"
CONTRACT = json.loads((SCRIPTS / "seed/contract/functions.json").read_text())
AREA = "logs"
FUNCTIONS = {"lookout::set_pipeline", "lookout::push_lines", "lookout::search_lines"}
SEEDS = (1, 2, 2 ** 63 + 5)
POOLS = ("GROK", "SYSLOG", "SYSLOG_LINES", "REDACTED", "FILTERS", "REDACTORS", "SECRETS", "PARSERS", "LANGUAGE",
         "OUTCOMES", "VERDICTS", "REJECTED", "KEEPING", "WHERES")


def load(name):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    with mock.patch.object(sys, "path", [str(SCRIPTS), *sys.path]):
        spec.loader.exec_module(module)
    return module


KIT = load("lk_cases_kit")
LOGS = load("lk_cases_logs")


def draw(seed, n=LOGS.COUNT[0], themes=LOGS.THEMES):
    return KIT.draw(AREA, themes, getattr(LOGS, "SHAPE", KIT.whole), seed, n)


def of(name):
    return tuple((theme, lib) for theme, lib in LOGS.THEMES if theme.__name__ == name)


def valid(schema, value):
    """Whether the value fits, by the keywords the requests of this area use."""
    number = isinstance(value, (int, float)) and not isinstance(value, bool)
    kinds = {"object": isinstance(value, dict), "array": isinstance(value, list), "string": isinstance(value, str),
             "boolean": isinstance(value, bool), "number": number, "integer": number and value == int(value)}
    if not any(kinds[kind] for kind in ([schema["type"]] if isinstance(schema["type"], str) else schema["type"])):
        return False
    if isinstance(value, dict):
        fields, more = schema.get("properties", {}), schema["additionalProperties"]
        return set(schema.get("required", ())) <= set(value) and all(
            valid(fields[k], v) if k in fields else bool(more) and valid(more, v) for k, v in value.items())
    if isinstance(value, list):
        return schema["minItems"] <= len(value) <= schema["maxItems"] and all(valid(schema["items"], v) for v in value)
    if isinstance(value, str):
        return len(value) >= schema.get("minLength", 0) and bool(re.search(schema.get("pattern", ""), value))
    return not number or schema.get("minimum", value) <= value <= schema.get("maximum", value)


def accepted(s):
    """Whether the contract takes the request, its instants included."""
    payload = {**s["payload"], "space": "x"}
    if not valid(CONTRACT[s["function"]]["request"], payload):
        return False
    try:
        for key in ("time", "start", "end"):
            datetime.strptime(payload.get(key, "2026-01-01T00:00:00")[:19], "%Y-%m-%dT%H:%M:%S")
    except ValueError:
        return False
    return True


class LookoutCasesLogs(unittest.TestCase):
    def test_the_same_seed_gives_the_same_cases(self):
        for seed in SEEDS:
            cases = draw(seed)
            self.assertTrue(cases == draw(seed))
            self.assertEqual([c["id"] for c in cases], [f"{AREA}-{n:04}" for n in range(1, LOGS.COUNT[0] + 1)])
            self.assertEqual(json.loads(json.dumps(cases)), cases)

    def test_two_seeds_share_no_case(self):
        public, hidden = ({KIT.whole(c["steps"]) for c in draw(seed)} for seed in (1, 2))
        self.assertEqual(len(public), LOGS.COUNT[0])
        self.assertFalse(public & hidden)

    def test_a_long_draw_finishes(self):
        for seed in range(20):
            self.assertEqual(len(draw(seed, 2 * LOGS.COUNT[0])), 2 * LOGS.COUNT[0])

    def test_enough_cases_need_the_library(self):
        for seed in SEEDS:
            for n in (LOGS.COUNT[1], 20, LOGS.COUNT[0]):
                self.assertGreaterEqual(sum(c["lib"] for c in draw(seed, n)), 0.3 * n)

    def test_every_step_calls_a_contract_function_of_the_area(self):
        self.assertEqual(set(LOGS.COMPARE), FUNCTIONS)
        self.assertLessEqual(FUNCTIONS, set(CONTRACT))
        called = set()
        for case in draw(2):
            self.assertGreater(len(case["steps"]), 2)
            for s in case["steps"]:
                self.assertEqual(set(s), {"function", "payload"})
                self.assertNotIn("space", s["payload"])
                called.add(s["function"])
        self.assertEqual(called, FUNCTIONS)

    def test_only_refusals_break_the_schema(self):
        for seed in SEEDS:
            for theme in LOGS.THEMES:
                broken = {s["function"] for c in draw(seed, 30, (theme,)) for s in c["steps"] if not accepted(s)}
                self.assertEqual(broken, FUNCTIONS if theme in of("refusals") else set(), theme[0].__name__)

    def test_every_listed_error_is_aimed_at(self):
        aimed = set()
        for case in draw(2):
            named = set()
            for s in case["steps"]:
                name, stream = s["function"], s["payload"].get("stream")
                if not accepted(s):
                    aimed.add((name, "invalid_argument"))
                elif name != "lookout::set_pipeline":
                    if stream not in named:
                        aimed.add((name, "not_found"))
                elif s["payload"]["program"] in LOGS.REJECTED:
                    aimed.add((name, "compile_error"))
                else:
                    named.add(stream)
        self.assertEqual(aimed, {(f, e["type"]) for f in FUNCTIONS for e in CONTRACT[f]["errors"]})

    def test_hidden_cases_draw_every_template(self):
        drawn, deal = {}, KIT.Dealer.deal

        def spy(r, pool, n):
            got = deal(r, pool, n)
            drawn.setdefault(str(pool), []).extend(got)
            return got
        with mock.patch.object(KIT.Dealer, "deal", spy):
            draw(2)
        for pool in [getattr(LOGS, name) for name in POOLS] + list(LOGS.REFUSED):
            self.assertEqual([item for item in pool if item not in drawn[str(pool)]], [])

    def test_a_number_asked_for_as_text_is_written_in_a_line(self):
        for _, lines, where in LOGS.GROK + LOGS.PARSERS:
            for asked in (where or {}).values():
                if isinstance(asked, str) and asked.isdigit():
                    self.assertRegex("\n".join(lines), rf"(?<!\d){asked}(?!\d)")
        self.assertEqual([w for _, _, w in LOGS.GROK if w and not all(isinstance(v, str) for v in w.values())], [])

    def test_a_rejected_program_calls_a_function_that_is_out_or_does_not_parse(self):
        text = json.dumps(CONTRACT["lookout::set_pipeline"])
        for program in LOGS.REJECTED:
            called = re.match(r"\.\w+ = (?:encode_base16\()?(\w+)!?\(", program)
            self.assertTrue(program == ". = {" or called and re.search(rf"\b{called[1]}\b", text), program)

    def test_no_line_leaves_the_year_to_the_clock(self):
        yearless = re.compile(r"\b[A-Za-z]{3} +\d+ +\d+:\d+")
        self.assertTrue(yearless.search("Oct  1 10:20:30 web su: x"))
        for seed in SEEDS:
            for case in draw(seed):
                for s in case["steps"]:
                    for line in s["payload"].get("lines", ()):
                        self.assertFalse(isinstance(line, str) and yearless.search(line), case["id"])

    def test_every_name_in_a_template_is_filled(self):
        left = r"(?<!\?)<([FGWR]|w|n|d|host|app|iso|isobad|pri|ip|status|httpd|bsd|uuid|card|ssn)>"
        for case in draw(2):
            for s in case["steps"]:
                self.assertNotRegex(json.dumps(s["payload"]), left)


if __name__ == "__main__":
    unittest.main()
