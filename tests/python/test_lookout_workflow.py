"""The Lookout grader's steps in the campaign's workflow, and its control workflow."""
import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github/workflows"
GROUP = "matrix.group_id == 'case-lookout-build'"
MINT, START, STOP = "Mint the answer key's token", "Start the Lookout grader", "Stop the Lookout grader"


def load(name):
    # BaseLoader: YAML 1.1 reads the key `on` as true.
    return yaml.load((WORKFLOWS / name).read_text(encoding="utf-8"), yaml.BaseLoader)


def named(steps, name):
    found, = (step for step in steps if step.get("name") == name)
    return found


class LookoutWorkflowTests(unittest.TestCase):
    def setUp(self):
        self.campaign = load("exact-stack-e2e.yml")
        self.groups = self.campaign["jobs"]["groups"]
        self.control = load("lookout-control.yml")
        self.control_job, = self.control["jobs"].values()

    def check_token(self, steps):
        step = named(steps, MINT)
        fixture = named(self.groups["steps"], "Mint private fixture token")
        self.assertEqual(step["uses"], fixture["uses"])
        self.assertEqual({key: value for key, value in step["with"].items() if not key.startswith(("app", "private"))},
                         {"owner": "iii-hq", "repositories": "e2e-lookout-key", "permission-contents": "read"})
        self.assertEqual(step["id"], "lookout_token")

    def test_the_three_steps_surround_the_group_and_run_for_it_alone(self):
        steps = self.groups["steps"]
        names = [step.get("name") for step in steps]
        order = ["Restore this campaign's contract", "Check out the group's fixtures", MINT, START,
                 "Execute common campaign group", STOP, "Package factual group evidence"]
        self.assertEqual(sorted(order, key=names.index), order)
        mint, start, stop = (named(steps, name) for name in (MINT, START, STOP))
        self.assertEqual([mint["if"], start["if"], stop["if"]], [GROUP, GROUP, f"always() && {GROUP}"])
        self.assertEqual([mint["continue-on-error"], start["continue-on-error"]], ["true", "true"])
        self.check_token(steps)

    def test_only_this_group_gets_the_result_folder(self):
        self.assertEqual(self.groups["env"]["HARNESS_E2E_LOOKOUT_RESULT_DIR"],
                         "${{ " + GROUP + " && format('{0}/target/lookout-result', github.workspace) || '' }}")

    def test_the_level_is_validated_and_reaches_a_script_by_the_environment_alone(self):
        steps = self.campaign["jobs"]["prepare"]["steps"]
        step = named(steps, "Validate the Lookout level")
        self.assertLess(steps.index(step), steps.index(named(steps, "Resolve the dispatch")))
        self.assertEqual((step["if"], step["env"]),
                         ("inputs.lookout_level != ''", {"LOOKOUT_LEVEL": "${{ inputs.lookout_level }}"}))
        for level, status in (("C2", 0), ("L4", 0), ("R2", 0), ("U2", 0), ("U4", 0), ("l4", 1), ("r2", 1), ("u2", 1), ("U3", 1),
                              ("L3", 1), ("L4 ", 1),
                              ("*", 1), ("$(exit 0)", 1)):
            with self.subTest(level):
                done = subprocess.run(["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", step["run"]],
                                      env={"PATH": os.environ["PATH"], "LOOKOUT_LEVEL": level}, capture_output=True)
                self.assertEqual(done.returncode, status)
        for job in self.campaign["jobs"].values():
            for step in job["steps"]:
                self.assertNotIn("inputs.lookout_level", step.get("run", ""))
        config = json.loads((ROOT / "scripts/lookout/ci.json").read_text())
        self.assertEqual([config["level"], *config["levels"]], ["C2", "L4", "R2", "U2", "U4"])

    def test_a_campaign_runs_the_unguided_level_unless_the_dispatch_names_one(self):
        # At C2 the default profile scores 100, so a comparison of profiles needs the level that leaves the
        # split and the languages to the agent. BaseLoader keeps the key `on` and reads the default as text.
        inputs = self.campaign["on"]["workflow_dispatch"]["inputs"]
        self.assertEqual(inputs["lookout_level"]["default"], "U2")

    def test_only_this_group_gets_the_level_and_only_the_whole_product_gets_more_time(self):
        whole = "${{ " + GROUP + " && (inputs.lookout_level == 'L4' || inputs.lookout_level == 'U4') && "
        self.assertEqual(self.groups["env"]["HARNESS_E2E_LOOKOUT_LEVEL"],
                         "${{ " + GROUP + " && inputs.lookout_level || '' }}")
        self.assertEqual(self.groups["timeout-minutes"], whole + "360 || 240 }}")
        self.assertEqual(self.groups["env"]["HARNESS_E2E_RUN_TIMEOUT_SECONDS"], whole + "19500 || 10800 }}")

    def test_the_unguided_levels_always_run_confined(self):
        # The checkout holds the rule U2 and U4 withhold (scripts/lookout): no dispatch can leave it readable.
        self.assertEqual(
            self.groups["env"]["HARNESS_E2E_SUBJECT_CONFINEMENT"],
            "${{ " + GROUP + " && (inputs.lookout_level == 'U2' || inputs.lookout_level == 'U4') && 'landlock' || "
            "inputs.subject_confinement || vars.HARNESS_E2E_SUBJECT_CONFINEMENT }}")

    def test_the_token_reaches_the_step_that_clones_alone(self):
        for steps, clones in ((self.groups["steps"], START),
                              (self.control_job["steps"], "Fetch the answer key and the reference")):
            holders = [step["name"] for step in steps if "steps.lookout_token.outputs.token" in json.dumps(step)]
            self.assertEqual(holders, [clones])

    def test_no_step_uploads_the_graders_folders(self):
        for job in (self.groups, self.control_job):
            for step in job["steps"]:
                if "upload" in step.get("uses", ""):
                    self.assertNotRegex(step["with"]["path"], r"(?i)runner[._]temp|lookout")
        self.assertNotIn("upload", (WORKFLOWS / "lookout-control.yml").read_text(encoding="utf-8").replace(
            "uploaded", ""))

    def test_the_control_is_dispatched_by_hand_in_the_trusted_environment(self):
        self.assertEqual(list(self.control["on"]), ["workflow_dispatch"])
        self.assertEqual(list(self.control["on"]["workflow_dispatch"]["inputs"]), ["iii_version"])
        self.assertEqual(self.control["permissions"], {"contents": "read"})
        self.assertEqual((self.control_job["environment"], self.control_job["runs-on"],
                          self.control_job["timeout-minutes"]), ("harness-e2e-trusted", "ubuntu-latest", "120"))
        self.check_token(self.control_job["steps"])
        secrets = set(re.findall(r"secrets\.(\w+)", json.dumps(self.control_job)))
        self.assertEqual(secrets, {"III_CI_APP_ID", "III_CI_APP_PRIVATE_KEY"})
        last = self.control_job["steps"][-1]
        self.assertEqual(last["if"], "always()")
        self.assertIn('sudo rm -rf "$RUNNER_TEMP/lookout"', last["run"])

    def test_the_control_accepts_only_the_results_it_names(self):
        full = {"stage": "graded", "functions": {"registered": 11, "of": 11}, "built": 1.0, "split_score": 1.0,
                "language_score": 1.0, "pass": True, "grader": {"seconds": 5, "error": None}}
        none = {**full, "stage": "compose", "built": 0, "pass": False}
        baseline = json.loads((ROOT / "scripts/lookout/ci.json").read_text())["levels"]["R2"]["baseline"]
        seed = {**full, "level": "R2", "built": baseline + 1e-9, "pass": False}
        edge = {**full, "level": "U2", "areas": {"one": 1.0, "edge": 1.0}, "edge": {"classes": 3, "failed": []}}
        for name, good, broken in (
                ("Hand in the reference", full,
                 [{"stage": "ready"}, {"functions": {"registered": 10, "of": 11}}, {"built": 0.99},
                  {"split_score": 0.5}, {"language_score": 0.5}, {"pass": False}, {"grader": {"error": "failed"}}]),
                ("Hand in an empty folder", none,
                 [{"stage": "snapshot"}, {"built": 0.1}, {"pass": True}, {"grader": {"error": "timeout"}}]),
                ("Hand in the seed of R2", seed,
                 [{"stage": "ready"}, {"functions": {"registered": 10, "of": 11}}, {"level": "C2"},
                  {"built": baseline + 1e-5}, {"built": baseline - 1e-5}, {"grader": {"error": "failed"}}]),
                ("Hand in the reference at U2", edge,
                 [{"stage": "ready"}, {"functions": {"registered": 10, "of": 11}}, {"built": 0.99},
                  {"split_score": 0.5}, {"language_score": 0.5}, {"pass": False}, {"level": "C2"},
                  {"areas": {"one": 1.0}}, {"areas": {"one": 1.0, "edge": 0.9}}, {"edge": None},
                  {"edge": {"classes": 3, "failed": ["k1"]}}, {"grader": {"error": "failed"}}])):
            expected = named(self.control_job["steps"], name)["env"]["EXPECTED"]
            for change, status in [({}, 0), *((change, 1) for change in broken)]:
                with self.subTest(name, change=change):
                    done = subprocess.run(["jq", "-e", "--argjson", "baseline", str(baseline), expected],
                                          input=json.dumps({**good, **change}), text=True, capture_output=True)
                    self.assertEqual(done.returncode, status, done.stderr)

    def test_the_control_hands_the_seed_of_r2_to_a_watcher_at_that_level(self):
        steps = self.control_job["steps"]
        start, hand_in = (named(steps, name) for name in ("Start the grader for the seed of R2",
                                                          "Hand in the seed of R2"))
        self.assertEqual([(step["env"]["DELIVERY"], step["env"]["LEVEL"]) for step in (start, hand_in)],
                         [("seed", "R2")] * 2)
        self.assertIn('watch --level "${LEVEL:-}" ', start["run"])
        self.assertIn('lk_ci.py seed --level "$LEVEL" "$round/seed"', hand_in["run"])
        self.assertIn('--argjson baseline "$(jq .levels.R2.baseline scripts/lookout/ci.json)"', hand_in["run"])
        for name in ("the reference", "an empty folder"):
            self.assertNotIn("LEVEL", named(steps, f"Start the grader for {name}")["env"])

    def test_the_control_hands_the_reference_to_a_watcher_at_u2_on_the_key_of_u2(self):
        steps = self.control_job["steps"]
        start, hand_in = (named(steps, name) for name in ("Start the grader for the reference at U2",
                                                          "Hand in the reference at U2"))
        self.assertEqual({key: start["env"][key] for key in ("DELIVERY", "LEVEL", "STORE")},
                         {"DELIVERY": "reference-u2", "LEVEL": "U2", "STORE": "store-u2"})
        self.assertEqual(hand_in["env"]["DELIVERY"], "reference-u2")
        self.assertIn('--store "$RUNNER_TEMP/lookout/${STORE:-store}"', start["run"])
        self.assertIn('if [[ "$DELIVERY" == reference* ]]; then\n  sudo install ', hand_in["run"])
        starts = [step for step in steps if step.get("name", "").startswith("Start the grader for ")]
        self.assertEqual([step["env"].get("STORE") for step in starts], [None, None, None, "store-u2"])
        # A round has a folder of its own beside the stores.
        rounds = [step["env"]["DELIVERY"] for step in starts]
        self.assertEqual(len({*rounds, "store", "control", "store-u2"}), 7)


class LookoutStepsRunTests(unittest.TestCase):
    """The steps' own scripts, with git on a local repository and stand-ins for sudo, docker and the grader."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.temp, self.checkout, self.bin = (self.root / name for name in ("temp", "checkout", "bin"))
        for path in (self.temp, self.checkout / "scripts/lookout", self.bin):
            path.mkdir(parents=True)
        for name, text in {
                "sudo": 'echo "sudo $*" >>"$CALLS"\n[[ "$1" == chown ]] || exec "$@"',
                "docker": 'echo "docker $*" >>"$CALLS"',
                "sleep": "exec /bin/sleep 0.1",
                "base64": "openssl base64 -A",  # macOS may not know -w0
                # Stays, as the watcher does, once the grader is announced.
                "python3": 'echo "python3 $*" >>"$CALLS"\necho "token:${STORE_TOKEN+set}${GIT_CONFIG_VALUE_0+set}" '
                           '>>"$CALLS"\n[[ -n "${BROKEN:-}" ]] && exit 1\n'
                           'echo {} >target/lookout-result/grader.json\nexec /bin/sleep 60'}.items():
            (self.bin / name).write_text(f"#!/usr/bin/env bash\n{text}\n")
            (self.bin / name).chmod(0o755)
        self.calls = self.root / "calls"
        self.calls.touch()
        remote = self.root / "remote/example/key.git"
        remote.mkdir(parents=True)
        config = self.root / "gitconfig"
        config.write_text(f'[url "file://{self.root}/remote/"]\n\tinsteadOf = https://github.com/\n'
                          "[user]\n\tname = t\n\temail = t@example.com\n")
        self.env = {"PATH": f"{self.bin}:{os.environ['PATH']}", "HOME": str(self.root), "CALLS": str(self.calls),
                    "GIT_CONFIG_GLOBAL": str(config), "GIT_CONFIG_NOSYSTEM": "1", "RUNNER_TEMP": str(self.temp),
                    "GITHUB_WORKSPACE": str(self.checkout), "STORE_TOKEN": "a-token",
                    "HARNESS_E2E_ARTIFACTS_DIR": str(self.checkout / "target/harness-e2e-exact-stack")}
        self.git = lambda *args: subprocess.run(["git", "-C", str(remote), *args], env=self.env, check=True,
                                                capture_output=True, text=True).stdout.strip()
        self.git("init", "-q", "-b", "cases")
        self.git("commit", "-q", "--allow-empty", "-m", "pinned")
        self.pin = self.git("rev-parse", "HEAD")
        self.git("commit", "-q", "--allow-empty", "-m", "later")
        self.git("checkout", "-q", "-b", "cases-l4")
        self.git("commit", "-q", "--allow-empty", "-m", "pinned at L4")
        self.l4_pin = self.git("rev-parse", "HEAD")
        self.git("checkout", "-q", "-b", "cases-u2")
        self.git("commit", "-q", "--allow-empty", "-m", "pinned at U2")
        self.u2_pin = self.git("rev-parse", "HEAD")
        self.git("checkout", "-q", "-b", "control")
        self.git("commit", "-q", "--allow-empty", "-m", "the reference")
        self.control_pin = self.git("rev-parse", "HEAD")

    def step(self, name, workflow="exact-stack-e2e.yml", job="groups", **env):
        config = {"store": {"repository": "example/key", "cases": {"branch": "cases", "commit": self.pin},
                            "control": {"branch": "control", "commit": self.control_pin}},
                  "levels": {"L4": {"cases": {"branch": "cases-l4", "commit": self.l4_pin}},
                             "R2": {"cases": {"branch": "cases", "commit": self.pin}, "graded_as": "C2"},
                             "U2": {"cases": {"branch": "cases-u2", "commit": self.u2_pin}, "graded_as": "C2"},
                             "U4": {"cases": {"branch": "cases-l4", "commit": self.l4_pin}, "graded_as": "L4"}}}
        (self.checkout / "scripts/lookout/ci.json").write_text(json.dumps(config))
        script = named(load(workflow)["jobs"][job]["steps"], name)["run"]
        return subprocess.run(["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", script], cwd=self.checkout,
                              env={**self.env, **env}, capture_output=True, text=True, timeout=60)

    def test_the_grader_starts_on_the_pinned_store_and_is_stopped(self):
        started = self.step(START)
        lookout = self.temp / "lookout"
        pid = int((lookout / "watch.pid").read_text())
        self.addCleanup(lambda: subprocess.run(["kill", str(pid)], capture_output=True))
        self.assertEqual(started.returncode, 0, started.stderr)
        self.assertIn("the Lookout grader is ready", started.stdout)
        self.assertEqual((lookout / "store/.git/HEAD").read_text().strip(), self.pin)
        config = (lookout / "store/.git/config").read_text()
        self.assertNotIn("a-token", config)
        self.assertNotIn("extraheader", config)
        self.assertEqual((lookout / "store").stat().st_mode & 0o077, 0)
        calls = self.calls.read_text()
        self.assertIn(f"sudo chown -R root:root {lookout}/store\n", calls)
        self.assertIn("token:\n", calls)
        self.assertIn("python3 scripts/lookout/lk_ci.py watch --level  --out ", calls)

        (lookout / "work/summary.txt").write_text('{"built": 1}\n')
        stopped = self.step(STOP)
        self.assertEqual(stopped.returncode, 0, stopped.stderr)
        self.assertIn('{"built": 1}', stopped.stdout)
        self.assertNotEqual(subprocess.run(["kill", "-0", str(pid)], capture_output=True).returncode, 0)
        self.assertIn("docker rm -f harness-e2e-lookout-grade\n", self.calls.read_text())
        self.assertFalse(lookout.exists())

    def test_the_level_names_the_store_and_reaches_the_watcher(self):
        for level, pin in (("C2", self.pin), ("L4", self.l4_pin), ("R2", self.pin), ("U2", self.u2_pin),
                           ("U4", self.l4_pin)):
            with self.subTest(level):
                self.assertEqual(self.step(START, HARNESS_E2E_LOOKOUT_LEVEL=level).returncode, 0)
                self.assertEqual((self.temp / "lookout/store/.git/HEAD").read_text().strip(), pin)
                self.assertIn(f"lk_ci.py watch --level {level} --out ", self.calls.read_text())
                self.assertEqual(self.step(STOP).returncode, 0)
                (self.checkout / "target/lookout-result/grader.json").unlink()  # a job has one watcher

    def test_the_control_fetches_each_key_at_its_pin(self):
        done = self.step("Fetch the answer key and the reference", "lookout-control.yml", "control")
        self.assertEqual(done.returncode, 0, done.stderr)
        for folder, pin in (("store", self.pin), ("control", self.control_pin), ("store-u2", self.u2_pin)):
            path = self.temp / "lookout" / folder
            self.assertEqual((path / ".git/HEAD").read_text().strip(), pin)
            self.assertEqual(path.stat().st_mode & 0o077, 0)
            self.assertIn(f"sudo chown -R root:root {path}\n", self.calls.read_text())

    def test_the_control_needs_every_case_of_the_reference_at_u2(self):
        lookout = self.temp / "lookout"
        (lookout / "control").mkdir(parents=True)
        (lookout / "control/reference.tar").touch()
        for delivery, value, status in (("reference-u2", 1, 0), ("reference-u2", 0.5, 1), ("reference", 0.5, 0)):
            with self.subTest(delivery, value=value):
                shutil.rmtree(lookout / delivery, ignore_errors=True)
                (lookout / delivery / "result").mkdir(parents=True)
                (lookout / delivery / "work/grade/grade").mkdir(parents=True)
                (lookout / delivery / "watch.pid").write_text("0")
                (lookout / delivery / "result/result.json").write_text('{"grader": {"seconds": 5}}')
                (lookout / delivery / "work/grade/grade/grade.json").write_text(
                    json.dumps({"cases": {"c1": 1, "c2": value}}))
                done = self.step("Hand in the reference at U2", "lookout-control.yml", "control", DELIVERY=delivery,
                                 EXPECTED=".grader.seconds == 5")
                self.assertEqual(done.returncode, status, done.stderr)
                self.assertEqual("a hidden case of the reference" in done.stdout, bool(status))
                self.assertNotIn("c2", done.stdout + done.stderr)

    def test_a_watcher_that_ends_is_not_waited_for(self):
        started = self.step(START, BROKEN="1")
        self.assertEqual(started.returncode, 0, started.stderr)
        self.assertIn("::warning::the Lookout grader is not ready", started.stdout)

    def test_a_commit_the_store_does_not_hold_starts_nothing(self):
        self.pin = "0" * 40
        self.assertNotEqual(self.step(START).returncode, 0)
        self.assertNotIn("python3", self.calls.read_text())
        self.assertEqual(self.step(STOP).returncode, 0)
        self.assertFalse((self.temp / "lookout").exists())


if __name__ == "__main__":
    unittest.main()
