import contextlib
import importlib.util
import io
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SAMPLE = ROOT / "tests/python/fixtures/lookout/rubric-sample.json"
RUBRIC = json.loads(SAMPLE.read_text())
TEMPLATE = (ROOT / "scripts/lookout/prereg-template.md").read_text()
PAIRS = {"claude": ("claude-iii", "claude-cli"), "codex": ("codex-iii", "codex-cli")}
RESET = 1_800_000_000  # 2027-01-15 08:00 UTC


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/lookout/{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


PAIR = load("lk_pair")


def section(report, title):
    """The text from a heading to the next one of its level or above."""
    depth, lines, out = title.split()[0], report.split("\n"), []
    for line in lines[lines.index(title) + 1:]:
        if line.startswith("#") and len(line.split()[0]) <= len(depth):
            break
        out.append(line)
    return "\n".join(out)


class LookoutPair(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        # The keys of lk_score.milestones(), kept in the grade by `cell` below.
        for patch in (mock.patch.dict(os.environ, LOOKOUT_RUBRIC=str(SAMPLE)),
                      mock.patch.object(PAIR.lk_score, "milestones", lambda grade, score: grade["milestones"])):
            patch.start()
            self.addCleanup(patch.stop)

    def write(self, path, value):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(value if isinstance(value, str) else json.dumps(value))

    def execution(self, name="run-1", fix=True, use="none planned"):
        folder = self.root / name
        if not folder.exists():
            self.write(folder / "prereg.md", TEMPLATE.replace("guide_fix_in: null", f"guide_fix_in: {json.dumps(fix)}")
                       .replace("other_plan_use: null", f"other_plan_use: {json.dumps(use)}")
                       .replace("prices: {}", "prices: {sample-9: {input: 1, output: 10, cache_read: 0.1, "
                                              "cache_write: 2}}"))
        return folder

    def cell(self, arm, block=1, level="L4", limit=None, built=0.5, void=None, fail=(), classes=("OK",), split=1,
             language=1, flags=(), merge=False, end="quiet", execution="run-1", failure=None, message=None):
        """The folder a finished trial leaves, with one worker per domain or, on `merge`, one for them all."""
        folder, vendor = self.execution(execution) / f"{arm}-b{block}", arm.endswith("-cli")
        domains = RUBRIC["levels"][level]["domains"]
        limit = limit or RUBRIC["levels"][level]["limit_min"]
        status = {"status": "failed", "failure": failure} if failure else {"status": "completed"}
        self.write(folder / "evidence/trial.json", {
            "arm": arm, "family": arm.split("-")[0], "level": level, "limit_min": limit, "effort": "high",
            "model": "sample-9", "model_id": "sample-9", "t0": 0, "t_end": 60, "end": end, "void": None,
            "tokens": None if vendor else 4000, "work": f"/Volumes/zz-owner/{execution}/{arm}-b{block}/work",
            "versions": {"commit": "c0ffee" + "0" * 34, "base_kit": {"version": "9.8.7", "files": {}}},
            **({"vendor_files": {"output_tokens": 777123, "lines": 3}} if vendor else {})})
        self.write(folder / "evidence/poll.jsonl", "".join(json.dumps(row) + "\n" for row in (
            {"minute": 1, "functions": [], "status": {}},
            {"minute": 7, "functions": ["lookout::x"], "status": status})))
        if vendor:
            self.write(folder / ("evidence/claude/projects/p/s.jsonl" if arm == "claude-cli" else
                                 "evidence/codex/sessions/rollout-1.jsonl"), json.dumps(message or {}) + "\n")
        else:
            self.write(folder / "evidence/sessions/root-1.json", {"messages": [{"message": message or {}}]})
            self.write(folder / "evidence/metrics.json", {"totals": {"by_model": [{
                "model": "sample/sample-9", "input_tokens": 1_000_000, "output_tokens": 4000,
                "cache_read_tokens": 0, "cache_write_tokens": 0}]}})
        self.write(folder / "parity.json", {
            "valid": not void, "void_reason": void, "credential_seen": [], "reach_attempts": [],
            "web": {"tools": {}, "curl_hosts": [], "url_hosts": ["named.example"]}})
        self.write(folder / "break.json", {"class": "V" if void else classes[0], "all": ["V"] if void else classes,
                                           "owner_hint": None, "evidence": [], "skills_read": ["sample-skill"]})
        if void:
            return folder
        owners = {name: ["one" if merge else f"w-{name}"] for name in domains}
        workers = sorted({names[0] for names in owners.values()})
        rung = {"reg": True, "live": True, "lang": bool(language), "own": bool(split) if len(domains) > 1 else None,
                "why": None}
        self.write(folder / "grade/work/grade.json", {
            "level": level, "stage": "graded", "lib_pass": {name: 1 for name in domains},
            "areas": {area: built for name in domains for area in RUBRIC["domains"][name]["areas"]},
            "workers": {name: {"runtime": "go", "manifests": {"go.mod": "require example.invalid/zz-sample-cobalt v1"},
                               "locks": {}} for name in workers},
            "milestones": {"start": "graded", "domains": {name: rung for name in domains}, "flows": None,
                           "counts": {key: [0, 0] if rung[key] is None else [rung[key] * len(domains), len(domains)]
                                      for key in ("reg", "live", "lang", "own")},
                           "pass": not fail, "fail": list(fail)}})
        self.write(folder / "grade/work/score.json", {
            "live": {name: True for name in domains}, "owners": owners, "flags": list(flags),
            "partition": [{"worker": name, "domains": [d for d in domains if owners[d] == [name]]} for name in workers],
            "split": {name: split for name in domains} if len(domains) > 1 else {},
            "language": {name: language for name in domains},
            "split_score": split if len(domains) > 1 else None, "language_score": language})
        self.write(folder / "grade/summary.json", {"built": built, "delivered": built, "built_ref": "work"})
        return folder

    def blocks(self, family, diffs, first=1, **fields):
        for block, diff in enumerate(diffs, first):
            for arm, built in zip(PAIRS[family], (0.4 + diff, 0.4)):
                self.cell(arm, block, built=built, **fields)

    def report(self, *names):
        folders = [str(self.root / name) for name in names or ("run-1",)]
        with contextlib.redirect_stdout(io.StringIO()) as out:
            PAIR.main(folders)
        self.said, last = out.getvalue(), Path(folders[-1])
        return json.loads((last / "report.json").read_text()), (last / "report.md").read_text()

    def contrast(self, data, family="claude", level="L4", on="built"):
        return next(row for row in data["families"][family]["contrasts"] if (row["level"], row["on"]) == (level, on))

    def test_a_void_cell_voids_its_block(self):
        self.blocks("claude", [0.1, 0.2])
        self.cell("claude-iii", 3, built=0.9)
        self.cell("claude-cli", 3, void="turn-idle")
        self.cell("claude-iii", 4)
        self.cell("claude-cli", 4)
        (self.root / "run-1/claude-cli-b4/grade/summary.json").unlink()  # its grading failed
        self.write(self.root / "run-1/cap.json", {"trials": [
            {"block": 5, "arm": "claude-cli", "level": "L4", "limit_min": 240}]})  # its host died
        data, report = self.report()
        self.assertEqual([row["block"] for row in self.contrast(data)["blocks"]], ["run-1 b1", "run-1 b2"])
        voids = data["families"]["claude"]["voids"]
        self.assertEqual([row["reason"] for row in voids["claude-cli"]["cells"]],
                         ["turn-idle", "not-graded", "no-record"])
        self.assertEqual((voids["claude-cli"]["void"], voids["claude-cli"]["started"]), (3, 5))
        self.assertIn("turn-idle", section(report, "## claude"))

    def test_a_block_missing_one_arm_counts_for_no_arm(self):
        self.blocks("claude", [0.1, 0.1, 0.1])
        self.cell("claude-iii", 4, built=1.0, classes=("D",))
        data, _ = self.report()
        self.assertEqual((self.contrast(data)["n"], self.contrast(data)["positive"]), (3, 3))
        row = next(row for row in data["families"]["claude"]["classes"] if row["class"] == "D")
        self.assertEqual((row["blocks"], row["of"]), ({"claude-iii": 0, "claude-cli": 0}, 3))
        # The same block number of another execution is another block.
        self.cell("claude-cli", 4, execution="run-2")
        data, _ = self.report("run-1", "run-2")
        self.assertEqual(self.contrast(data)["n"], 3)

    def test_under_six_blocks_prints_baseline_only_and_the_sign_count(self):
        self.blocks("claude", [0.1, -0.2, 0.3, 0.1, 0.1])
        data, report = self.report()
        row = self.contrast(data)
        self.assertEqual((row["verdict"], row["n"], row["positive"]), ("BASELINE_ONLY", 5, 4))
        self.assertNotIn("interval", row)
        text = section(report, "### Contrasts of claude")
        for part in ("BASELINE_ONLY", "4 of 5 blocks positive", "+0.300", "-0.200"):
            self.assertIn(part, text)
        self.assertIn("claude: BASELINE_ONLY", self.said)

    def test_six_blocks_print_an_outcome_and_the_realised_mdd_for_the_primary_contrast_only(self):
        diffs = [0.1, 0.2, 0.3, 0.1, 0.2, 0.3]
        self.blocks("claude", diffs)
        data, report = self.report()
        row = self.contrast(data)
        self.assertEqual((row["verdict"], row["sign_test_p"], row["resamples"]), ("better", 0.03125, 462))
        self.assertAlmostEqual(row["mdd"], 2.80 * 0.0894427191 / 6 ** 0.5)
        self.assertEqual(row["interval"], list(PAIR.tb_pair.bootstrap([b["diff"] for b in row["blocks"]])))
        for other in ("split_score", "language_score"):
            self.assertFalse({"verdict", "interval", "mdd", "sign_test_p"} & set(self.contrast(data, on=other)))
        text = section(report, "### Contrasts of claude")
        self.assertNotIn("BASELINE_ONLY", text)
        self.assertEqual((text.count("outcome"), text.count("realised mdd")), (1, 1))
        self.assertIn("10000 draws of 462 possible resamples", text)

    def test_table_gap_is_listed_for_the_owner_and_scores_zero(self):
        self.cell("claude-iii", level="L2", language=0, flags=["TABLE_GAP:birch", "MANIFEST_MISSING:birch"],
                  classes=("L",))
        data, report = self.report()
        self.assertEqual(data["families"]["claude"]["trials"][0]["language_score"], 0)
        text = section(report, "### For the owner to rule on")
        self.assertIn("TABLE_GAP:birch", text)
        self.assertIn("scores 0", text)
        self.assertIn("MANIFEST_MISSING:birch", text)
        self.assertIn("claude-iii: the Default profile of iii/base; claude-cli: the iii note",
                      section(report, "### Classes of claude"))

    def test_under_three_blocks_classes_are_candidates(self):
        self.blocks("claude", [0, 0], classes=("E", "P"))
        data, report = self.report()
        rows = {row["class"]: row for row in data["families"]["claude"]["classes"]}
        self.assertEqual(set(rows), {"E", "P"})
        self.assertEqual((rows["P"]["owner"], rows["P"]["trials"]), ("candidate", {"claude-iii": 2, "claude-cli": 2}))
        self.assertIn("| candidate |", section(report, "### Classes of claude"))
        # By definition, not by count.
        self.cell("claude-cli", 3, classes=("H1",))
        data, _ = self.report()
        self.assertEqual({row["class"]: row["owner"] for row in data["families"]["claude"]["classes"]}["H1"],
                         "the arm's own harness")

    def test_an_owner_needs_two_blocks_of_one_arm_and_none_of_the_other(self):
        def owners(iii, cli, family="claude"):
            for block, pair in enumerate(zip(iii, cli), 1):
                for arm, name in zip(PAIRS[family], pair):
                    self.cell(arm, block, classes=(name,))
            data, _ = self.report()
            return {row["class"]: row["owner"] for row in data["families"][family]["classes"]}
        self.assertEqual(owners(("E", "E", "OK"), ("OK", "OK", "OK")), {"E": "iii side, claude"})
        self.assertEqual(owners(("E", "E", "OK"), ("OK", "OK", "E")), {"E": "no owner"})
        self.assertEqual(owners(("E", "OK", "OK"), ("OK", "OK", "OK")), {"E": "no owner"})
        self.assertEqual(owners(("OK", "OK", "OK"), ("E", "E", "OK")), {"E": "the vendor harness of claude-cli"})
        self.assertEqual(owners(("E", "E", "OK"), ("OK", "E", "E")), {"E": "the model of claude"})
        # Only where the families agree are they read together.
        self.assertEqual(owners(("E", "E", "OK"), ("OK", "E", "E"), "codex"), {"E": "the task"})
        self.assertEqual(owners(("E", "E", "OK"), ("OK", "OK", "OK"), "codex"), {"E": "iii side, codex"})
        self.assertEqual(owners(("E", "E", "OK"), ("OK", "OK", "OK")), {"E": "the iii harness"})

    def test_a_merge_is_shown_before_its_split_score(self):
        self.cell("claude-iii", level="L3", split=0, merge=True, flags=["MERGE:birch+ember"])
        _, report = self.report()
        text = section(report, "## claude")
        self.assertLess(text.index("MERGE:birch+ember"), text.index("split_score"))
        self.assertLess(text.index("| one | birch, ember | go |"), text.index("split_score"))
        # The library is looked up where the worker's runtime has a row, and named with its file.
        folder = self.cell("claude-iii", 2)
        score = json.loads((folder / "grade/work/score.json").read_text())
        score["partition"].insert(1, {"worker": "w-two", "domains": ["dune", "flint"]})
        self.write(folder / "grade/work/score.json", score)
        _, report = self.report()
        rows = [line for line in section(report, "#### run-1 claude-iii b2, L4, 240 min").split("\n") if "w-" in line]
        self.assertTrue(rows[0].startswith("| w-two | dune, flint |"), rows)
        self.assertIn("| w-cobalt | cobalt | go | example.invalid/zz-sample-cobalt in go.mod |", report)
        self.assertIn("| w-ember | ember | go | n/a |", report)

    def test_families_are_never_pooled(self):
        self.blocks("claude", [0.1] * 3)
        self.blocks("codex", [0.1] * 3)
        data, report = self.report()
        for family in PAIRS:
            self.assertEqual((self.contrast(data, family)["n"], self.contrast(data, family)["verdict"]),
                             (3, "BASELINE_ONLY"))
        self.assertNotIn("6 blocks", report)

    def test_no_cross_family_contrast_is_printed(self):
        self.blocks("claude", [0.1] * 6)
        self.blocks("codex", [-0.1] * 6)
        data, report = self.report()
        self.assertEqual({row["pair"] for family in data["families"].values() for row in family["contrasts"]},
                         {"claude-iii - claude-cli", "codex-iii - codex-cli"})
        for line in report.split("\n"):
            self.assertFalse("claude" in line and "codex" in line, line)
        self.assertNotIn("codex", section(report, "## claude"))

    def test_the_report_never_prints_a_credential(self):
        token, home = "sk-" + "ant-oat01-" + "Zz9" * 12, "/Users/zz-owner"  # split for the token scan
        self.execution(use=f"ask zz-owner@mail.example at {home}/plans")
        folder = self.cell("claude-iii", void="usage-limit", failure={"code": "llm.usage_limit", "details": {
            "usage_limit": True, "window": "week", "resets_at_ms": RESET * 1000, "account": "zz-account"}})
        parity = json.loads((folder / "parity.json").read_text())
        parity.update(credential_seen=[{"file": f"work/{token}", "line": 3}], reach_attempts=[
            {"file": "evidence/claude/projects/-Volumes-zz-owner-run-1/s.jsonl", "line": 9, "path": f"{home}/.ssh"}])
        self.write(folder / "parity.json", parity)
        self.write(folder / "break.json", {"class": "V", "all": ["V"], "evidence": [], "skills_read": [
            f"a/{token}", {"id": "eyJhbGciOi.eyJzdWIi.c2ln"}, "zz|pipe"]})
        self.write(folder / "evidence/credential.json", {"account": "zz-account", "credential_seen": []})
        self.report()
        for name in ("report.json", "report.md"):
            text = (self.root / "run-1" / name).read_text()
            for secret in (token, "Zz9Zz9", "zz-owner", "zz-account", "eyJ", "mail.example"):
                self.assertNotIn(secret, text, name)
        self.assertIn("credential seen: 1", text)
        self.assertIn("reach attempts: 1", text)
        self.assertIn("zz\\|pipe", text)

    def test_a_reset_time_in_words_leaves_the_account_out(self):
        for block, (said, kept) in enumerate((
                ("resets 3pm (Europe/Lisbon) zz-account", "resets 3pm (Europe/Lisbon)"),
                ("resets Oct 9 at 5:30pm (zz-account)", "resets Oct 9 at 5:30pm"),
                ("Please reset your password for account zz-account", None)), 1):
            self.cell("claude-iii", block, void="usage-limit", failure={
                "code": "llm.usage_limit", "message": f"usage limit reached. {said}"})
            data, _ = self.report()
            self.assertEqual(data["families"]["claude"]["trials"][-1]["limits"], [{"window": None, "resets": kept}])
        self.assertNotIn("zz-account", (self.root / "run-1/report.json").read_text())

    def test_a_usage_limit_behind_another_reason_counts_for_the_plan(self):
        self.execution(use="the owner writes code in the evenings")
        for block in (1, 2):
            folder = self.cell("claude-cli", block, void="transcript")
            self.cell("claude-iii", block)
            data, report = self.report()
            self.assertTrue(data["families"]["claude"]["voids"]["claude-cli"]["fits"])
            parity = json.loads((folder / "parity.json").read_text())
            self.write(folder / "parity.json", {**parity, "void_reasons": ["transcript", "usage-limit"]})
        data, report = self.report()
        voids = data["families"]["claude"]["voids"]["claude-cli"]
        self.assertEqual((voids["fits"], [row["reason"] for row in voids["cells"]]),
                         (False, ["transcript", "transcript"]))
        self.assertEqual([row["limits"] for row in voids["cells"]], [[{"window": None, "resets": None}]] * 2)
        self.assertIn("claude-cli did not fit the plan", report)

    def test_limit_voids_are_reported_per_arm(self):
        self.execution(use="the owner writes code in the evenings")
        limited = {"code": "llm.usage_limit", "details": {"window": "five_hour", "resets_at_ms": RESET * 1000}}
        self.cell("claude-iii", 1, void="usage-limit", failure=limited)
        self.cell("claude-cli", 1)
        _, report = self.report()
        self.assertNotIn("did not fit the plan", report)
        self.cell("claude-iii", 2, void="usage-limit", message={
            "role": "assistant", "content": [], "stop_reason": "error", "error_details": {
                "usage_limit": True, "window": "week", "resets_at_ms": RESET * 1000}})
        self.cell("claude-cli", 2)
        self.cell("codex-cli", 1, void="usage-limit", message={
            "type": "event_msg", "payload": {"type": "token_count", "rate_limits": {
                "primary": {"used_percent": 100.0, "window_minutes": 300, "resets_at": RESET},
                "secondary": {"used_percent": 5.0, "window_minutes": 10080, "resets_at": RESET + 9}}}})
        self.cell("codex-iii", 1, void="usage-limit", failure={"code": "llm.permanent"}, message={
            "role": "assistant", "content": [], "stop_reason": "error", "error_message":
                json.dumps({"error": {"type": "usage_limit_reached", "resets_at": RESET}})})
        data, report = self.report()
        voids = {**data["families"]["claude"]["voids"], **data["families"]["codex"]["voids"]}
        at = "2027-01-15 08:00 UTC"
        self.assertEqual([row["limits"] for row in voids["claude-iii"]["cells"]],
                         [[{"window": "five_hour", "resets": at}], [{"window": "week", "resets": at}]])
        self.assertEqual(voids["codex-cli"]["cells"][0]["limits"], [{"window": "300 min", "resets": at}])
        self.assertEqual(voids["codex-iii"]["cells"][0]["limits"], [{"window": None, "resets": at}])
        self.assertEqual([(arm, row["void"], row["started"], row["fits"]) for arm, row in voids.items()], [
            ("claude-iii", 2, 2, False), ("claude-cli", 0, 2, True), ("codex-iii", 1, 1, True),
            ("codex-cli", 1, 1, True)])
        text = section(report, "### Void cells of claude")
        for part in ("claude-iii did not fit the plan", "the owner writes code in the evenings", "2 of 2", at, "4000"):
            self.assertIn(part, text)
        self.assertNotIn("did not fit", section(report, "## codex"))

    def test_ladder_table_is_per_family(self):
        self.cell("claude-iii", level="L1", built=0.9)
        self.cell("claude-iii", 2, limit=45, split=0, fail=["built"])
        self.cell("claude-iii", 3, built=0.8)
        self.cell("codex-iii", 1, level="L2", built=0.9, execution="run-2")
        self.write(self.root / "reach.json", {"names": {"zz-there": True, "zz-absent": False}})
        data, report = self.report("run-1", "run-2")
        self.assertIn("names: zz-there. It does not name: zz-absent.", report)
        self.assertIn(PAIR.ROUTES["claude"], section(report, "## claude"))
        self.assertIn("| run-1 claude-iii b3 | 0.800 | folder | 0.800 | 1.000 | 1.000 |" + " 0.800 |" * 7,
                      section(report, "### Values of claude"))
        self.assertIn("the best built is 0.800: at 0.7 or more", section(report, "### Ladder of claude"))
        head = next(line for line in section(report, "### Ladder of claude").split("\n") if line.startswith("| arm"))
        self.assertEqual(head, "| arm | L1, 45 min, commit c0ffee000000 | L4, 45 min, commit c0ffee000000 | "
                               "L4, 240 min, commit c0ffee000000 |")
        self.assertIn("L2, 45 min", section(report, "### Ladder of codex"))
        text = section(report, "### Milestones of claude")
        self.assertIn("| run-1 claude-iii b2, L4, 45 min, folder | graded | 6 of 6 | 6 of 6 | 6 of 6 | 0 of 6 |", text)
        self.assertIn("| run-1 claude-iii b1, L1, 45 min, folder | graded | 1 of 1 | 1 of 1 | 1 of 1 | n/a |", text)
        self.assertIn("first function at minute 7", section(report, "### Ladder of claude"))
        # A level run under another limit than its own says nothing of the ladder.
        self.assertIsNone(data["families"]["claude"]["stops"]["claude-iii"]["level"])
        self.cell("claude-iii", 9, level="C2")
        with self.assertRaisesRegex(SystemExit, "C2"):
            self.report("run-1", "run-2")

    def test_stop_is_the_lowest_failed_level_and_a_candidate_under_three_blocks(self):
        self.cell("claude-iii", 1, level="L1")
        self.cell("claude-iii", 2, level="L2", void="turn-idle")
        self.cell("claude-iii", 3, level="L3", fail=["own:birch"])
        self.cell("claude-iii", 4, level="L4", fail=["built"])
        data, report = self.report()
        stop = data["families"]["claude"]["stops"]["claude-iii"]
        self.assertEqual((stop["level"], stop["candidate"], stop["void_below"]), ("L3", True, ["L2"]))
        self.assertIn("claude-iii: stop L3 (failed 1 of 1 valid trials), candidate, L2 under it is void",
                      section(report, "### Ladder of claude"))
        for block in (5, 6, 7):
            for arm in PAIRS["claude"]:
                self.cell(arm, block, level="L3", fail=["own:birch"])
        data, _ = self.report()
        self.assertFalse(data["families"]["claude"]["stops"]["claude-iii"]["candidate"])

    def test_a_pass_above_a_fail_is_flagged(self):
        self.cell("claude-iii", 1, level="L2", fail=["lang:birch"])
        self.cell("claude-iii", 2, level="L3")
        self.cell("claude-cli", 1, level="L2")
        self.cell("claude-cli", 2, level="L3", fail=["own:birch"])
        data, report = self.report()
        stops = data["families"]["claude"]["stops"]
        self.assertEqual((stops["claude-iii"]["non_monotone"], stops["claude-cli"]["non_monotone"]), (True, False))
        self.assertEqual(report.count("non-monotone"), 1)

    def test_no_outcome_rule_or_cross_level_contrast_below_l4(self):
        self.blocks("claude", [0.1] * 7, level="L1")
        self.blocks("claude", [0.1] * 5, first=8, level="L4")
        self.blocks("claude", [0.1] * 6, first=20, level="L4", limit=45)
        data, _ = self.report()
        built = [row for row in data["families"]["claude"]["contrasts"] if row["on"] == "built"]
        self.assertEqual([(row["level"], row["limit_min"], row["n"], row["verdict"]) for row in built],
                         [("L1", 45, 7, "BASELINE_ONLY"), ("L4", 45, 6, "BASELINE_ONLY"),
                          ("L4", 240, 5, "BASELINE_ONLY")])
        self.assertFalse(any("interval" in row for row in built))
        self.assertEqual(self.contrast(data, level="L1", on="split_score")["n"], 0)  # n/a, not 0

    def test_at_the_limit_and_before_the_guide_fix_marks(self):
        self.execution("run-1", fix=False)
        self.cell("claude-iii", 1, level="L2", fail=["reg:birch"], end="limit")
        self.cell("claude-cli", 1, level="L2", end="limit")
        self.cell("claude-cli", 2, level="L2", void="turn-idle")
        self.cell("claude-iii", 1, level="L3", fail=["own:birch"], execution="run-2")
        self.cell("claude-cli", 1, level="L3", execution="run-2")
        data, report = self.report("run-1", "run-2")
        self.assertEqual(report.count("at the limit"), 1)
        marked, seen = [], []
        for line in report.split("\n"):
            for part in line.replace("<br>", "|").split("|"):
                if "run-1 " in part:
                    marked.append("before the guide fix" in part)
                elif "run-2 " in part:
                    seen.append("before the guide fix" in part)
        self.assertTrue(marked and all(marked) and seen and not any(seen))
        rows = data["families"]["claude"]["contrasts"]
        self.assertEqual({(row["level"], row["before_the_guide_fix"]) for row in rows}, {("L2", True), ("L3", False)})
        text = section(report, "### Contrasts of claude")
        self.assertIn("- claude-iii - claude-cli on built, L2, 45 min (before the guide fix):", text)
        self.assertIn("- claude-iii - claude-cli on built, L3, 90 min:", text)
        for unsaid in (TEMPLATE, "```yaml\n```\n"):
            self.write(self.root / "run-1/prereg.md", unsaid)
            with self.assertRaisesRegex(SystemExit, "guide_fix_in"):
                self.report("run-1", "run-2")

    def test_vendor_tokens_are_never_in_a_contrast(self):
        self.blocks("claude", [0.1] * 6)
        data, report = self.report()
        self.assertEqual({row["on"] for row in data["families"]["claude"]["contrasts"]},
                         {"built", "split_score", "language_score"})
        self.assertNotIn("777123", section(report, "### Contrasts of claude"))
        for line in report.split("\n"):
            self.assertEqual("777123" in line, "vendor files" in line, line)
        # The iii arm's own, at the preregistered prices.
        self.assertIn("4000 output tokens, worth $1.04 at API prices (information only)", report)
        # Counts the harness calls a lower bound are marked as one.
        metrics = self.root / "run-1/claude-iii-b1/evidence/metrics.json"
        totals = json.loads(metrics.read_text())["totals"]
        self.write(metrics, {"totals": {**totals, "unreported_generations": 2}})
        self.assertEqual(self.report()[1].count(
            "at least 4000 output tokens, worth at least $1.04 at API prices (information only)"), 1)

    def test_no_other_harness_is_said_only_when_no_iii_trial_reached_one(self):
        said = "with no other harness in its reach"
        folder = self.cell("claude-iii", void="turn-idle")
        self.assertIn("iii/base at 9.8.7, " + said, self.report()[1])
        # Void for an earlier reason, which is the only one an older parity.json names.
        for key in ("tree.sessions.harness", "harness::spawn", "acp-sample::task", "iii call acp-sample::task"):
            self.write(folder / "break.json", {"class": "V", "all": ["V"], "skills_read": [], "evidence": [
                {"file": "evidence/trial.json", "key": "void"}, {"file": "evidence/poll.jsonl", "key": key}]})
            self.assertNotIn(said, self.report()[1], key)
        self.cell("claude-iii", void="other-harness")
        self.assertNotIn(said, self.report()[1])


if __name__ == "__main__":
    unittest.main()
