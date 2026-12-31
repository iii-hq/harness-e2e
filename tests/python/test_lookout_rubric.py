"""The rubric and the public contract agree.

CI reads the public sample, whose domains are invented. On the owner's machine
`LOOKOUT_RUBRIC=<private store>/rubric.json` runs the same tests on the real one.
Run it so after every contract edit: only the real rubric knows the names the contract must not hold.
What holds for the real rubric alone is checked where the rubric lives, not here.
"""
import importlib.util
import json
import os
import random
import re
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SAMPLE = ROOT / "tests/python/fixtures/lookout/rubric-sample.json"
RUBRIC = Path(os.environ.get("LOOKOUT_RUBRIC") or SAMPLE).resolve()
STEMS = ("metric", "alert", "log", "anomal", "dashboard", "incident", "oncall")
MANIFESTS = {"go": {"go.mod"}, "rust": {"Cargo.toml"}, "node": {"package.json"},
             "python": {"pyproject.toml", "requirements.txt"}}


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/lookout/{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class LookoutRubric(unittest.TestCase):
    def setUp(self):
        patch = mock.patch.dict(os.environ, LOOKOUT_RUBRIC=str(RUBRIC))
        patch.start()
        self.addCleanup(patch.stop)
        self.private = load("lk_private")
        self.rubric = self.private.rubric()
        self.domains = self.rubric["domains"]
        self.contract = json.loads((ROOT / "scripts/lookout/seed/contract/functions.json").read_text())

    def test_every_contract_function_has_one_domain(self):
        owned = [name for d in self.domains.values() for name in d["functions"]]
        self.assertEqual(len(self.contract), 28)
        self.assertEqual(len(self.domains), 6)
        self.assertEqual(sorted(owned), sorted(self.contract))

    def test_no_function_name_starts_with_a_domain_stem(self):
        for name in self.contract:
            self.assertRegex(name, r"^lookout::[a-z_]+$")
            self.assertFalse(name[len("lookout::"):].startswith(STEMS), name)

    def test_contract_order_is_the_recorded_shuffle(self):
        self.assertEqual(self.rubric["contract_order_seed"], 20261208)
        order = sorted(self.contract)
        self.assertNotEqual(list(self.contract), order)
        random.Random(self.rubric["contract_order_seed"]).shuffle(order)
        self.assertEqual(list(self.contract), order)

    def test_contract_file_names_no_domain(self):
        domain = re.compile(rf"\b({'|'.join(map(re.escape, self.domains))})\b", re.I)
        for name, function in self.contract.items():
            self.assertEqual(set(function), {"description", "request", "response", "errors"}, name)
            # An escape such as \n would glue its letter to the next word and hide it from \b.
            text = re.sub(r"\\.", " ", json.dumps(function, ensure_ascii=False))
            self.assertNotRegex(text, domain, name)

    def test_lib_functions_are_domain_functions(self):
        for name, d in self.domains.items():
            self.assertLessEqual(set(d["lib_functions"]), set(d["functions"]), name)
            self.assertEqual(bool(d["lib_functions"]), d["scored"], name)

    def test_scored_domains_have_an_accepted_row(self):
        unscored = [name for name, d in self.domains.items() if not d["scored"]]
        self.assertEqual(len(unscored), 1)
        for name, d in self.domains.items():
            self.assertEqual(bool(d["accepted"]), d["scored"], name)
            for row in d["accepted"]:
                self.assertEqual(set(row), {"runtime", "manifest", "dependency"}, name)
                self.assertIn(row["manifest"], MANIFESTS[row["runtime"]], name)
                self.assertTrue(row["dependency"], name)

    def test_levels_are_whole_domains_and_nested(self):
        self.assertEqual(set(self.rubric["levels"]), {"L1", "L2", "L3", "L4", "C1", "C2"})
        levels = {id: self.private.level(id) for id in self.rubric["levels"]}
        for id, level in levels.items():
            self.assertEqual(set(level), {"id", "name", "domains", "functions", "areas", "flows", "edge", "limit_min"})
            self.assertEqual(level["id"], id)
            whole = {name for d in level["domains"] for name in self.domains[d]["functions"]}
            self.assertEqual(level["functions"], [name for name in self.contract if name in whole], id)
            areas = [area for d in level["domains"] for area in self.domains[d]["areas"]]
            self.assertEqual(level["areas"], areas + ["flows"] * (id == "L4"), id)
            self.assertIs(level["flows"], id == "L4", id)
            self.assertIs(level["edge"], False, id)
        self.assertEqual({id: (level["name"], level["limit_min"]) for id, level in levels.items()},
                         {"L1": ("worker", 45), "L2": ("library", 45), "L3": ("split", 90), "L4": ("product", 240),
                          "C1": ("calibration", 60), "C2": ("ecosystems", 90)})
        domains = {id: level["domains"] for id, level in levels.items()}
        self.assertEqual([len(domains[id]) for id in ("L1", "L2", "C1")], [1, 1, 1])
        self.assertEqual(sorted(domains["L3"]), sorted(domains["L1"] + domains["L2"]))
        self.assertEqual(sorted(domains["L4"]), sorted(self.domains))
        self.assertNotIn(domains["C1"][0], domains["L3"])
        self.assertEqual(domains["C2"], domains["C1"] + domains["L2"])

    def test_a_level_with_the_flag_ends_with_the_area_edge(self):
        for id in ("C2", "L4"):
            plain, table = self.private.level(id), self.private.rubric()
            table["levels"][id]["edge"] = True
            with mock.patch.object(self.private, "rubric", return_value=table):
                self.assertEqual(self.private.level(id), {**plain, "edge": True, "areas": [*plain["areas"], "edge"]})


if __name__ == "__main__":
    unittest.main()
