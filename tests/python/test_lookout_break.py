"""Each fixture under `fixtures/lookout/trials/` is a trial of one arm that broke nowhere. A test copies one,
changes the one thing it is about, and reads what `lk_break.py` writes."""
import hashlib
import importlib.util
import json
import shutil
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
TRIALS = ROOT / "tests/python/fixtures/lookout/trials"
CANARY = "canary-of-the-tests"
OWNER = "/home/sample-owner"


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/lookout/{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


BREAK = load("lk_break")


def said(*content, **fields):
    return {"message": {"role": "assistant", "content": list(content), "stop_reason": "end", **fields}}


def agent_call(function, payload):
    return {"type": "function_call", "id": "c9", "function_id": "agent_call",
            "arguments": {"function": function, "payload": payload}}


def bash(command):
    """A line of Claude Code's session file."""
    return {"type": "assistant", "message": {"id": "m9", "content": [
        {"type": "tool_use", "name": "Bash", "input": {"command": command}}]}}


class Trial:
    def __init__(self, folder):
        self.dir = Path(folder)

    def edit(self, path, change):
        file = self.dir / path
        value = json.loads(file.read_text())
        change(value)
        file.write_text(json.dumps(value))

    def write(self, path, value):
        file = self.dir / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(json.dumps(value))

    def record(self, **fields):
        self.edit("evidence/trial.json", lambda record: record.update(fields))

    def poll(self, **fields):
        """Changes the last poll; `status` is merged into the root's."""
        file = self.dir / "evidence/poll.jsonl"
        *before, last = file.read_text().splitlines()
        last = json.loads(last)
        last["status"].update(fields.pop("status", {}))
        file.write_text("\n".join([*before, json.dumps({**last, **fields})]) + "\n")

    def say(self, *entries, session="root-1"):
        self.edit(f"evidence/sessions/{session}.json", lambda answer: answer["messages"].extend(entries))

    def append(self, pattern, *lines):
        file, = self.dir.glob(pattern)
        with file.open("a") as f:
            f.writelines(json.dumps(line) + "\n" for line in lines)

    def models(self, *rows):
        self.edit("evidence/metrics.json", lambda metrics: metrics["totals"].update(by_model=[
            {"provider": "claude-code", "model": model, "output_tokens": tokens} for model, tokens in rows]))

    def grade(self, ref="work", **fields):
        file = f"grade/{ref}/grade.json"
        self.write(file, {**json.loads((self.dir / "grade/work/grade.json").read_text()), **fields})

    def run(self):
        BREAK.main([str(self.dir)])
        return tuple(json.loads((self.dir / name).read_text()) for name in ("parity.json", "break.json"))


class LookoutBreak(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        (self.tmp / "CANARY").write_text(CANARY + "\n")
        self.note = self.tmp / "iii-note.txt"
        for patch in (mock.patch.object(BREAK.lk_stack, "CANARIES", (str(self.tmp / "CANARY"), str(self.tmp / "none"))),
                      mock.patch.object(BREAK.lk_stack, "OWNER_HOME", OWNER),
                      mock.patch.object(BREAK, "NOTE", self.note),
                      mock.patch("builtins.print")):
            patch.start()
            self.addCleanup(patch.stop)

    def trial(self, arm):
        folder = tempfile.mkdtemp(dir=self.tmp)
        shutil.copytree(TRIALS / arm, f"{folder}/{arm}-b1")
        return Trial(f"{folder}/{arm}-b1")

    def assertVoid(self, trial, reason):
        parity, broke = trial.run()
        self.assertEqual((parity["valid"], parity["void_reason"]), (False, reason))
        self.assertEqual((broke["class"], broke["all"][0]), ("V", "V"))
        return parity, broke

    def assertClass(self, trial, name):
        parity, broke = trial.run()
        self.assertEqual((parity["valid"], parity["void_reason"]), (True, None))
        self.assertEqual(broke["class"], name)
        return broke

    # Parity.

    def test_a_subagent_on_another_model_voids_the_cell(self):
        trial = self.trial("claude-iii")
        trial.models(("claude-code/claude-sample-9", 970), ("claude-code/claude-other-5", 30))
        parity, _ = self.assertVoid(trial, "model")
        self.assertEqual(parity["model_share"], 0.97)
        self.assertEqual(parity["other_models"], {"claude-code/claude-other-5": 30})
        # Claude Code repeats a message's usage on the line of each of its blocks.
        trial = self.trial("claude-cli")
        usage = {"type": "assistant", "message": {"id": "a1", "model": "claude-other-5", "content": [],
                                                  "usage": {"output_tokens": 30}}}
        trial.append("evidence/claude/projects/p/s1.jsonl", usage, usage)
        parity, _ = self.assertVoid(trial, "model")
        self.assertEqual(parity["model_evidence"], "session-files")
        self.assertEqual(parity["model_share"], 1000 / 1030)
        trial = self.trial("codex-cli")
        trial.append("evidence/codex/**/rollout-*.jsonl", {"type": "turn_context", "payload": {"model": "other-5"}},
                     {"type": "event_msg", "payload": {"type": "token_count", "rate_limits": None,
                                                       "info": {"total_token_usage": {"output_tokens": 1100}}}})
        parity, _ = self.assertVoid(trial, "model")
        self.assertEqual((parity["model_evidence"], parity["other_models"]), ("rollout", {"other-5": 100}))
        # Tokens nobody counted are not zero.
        trial = self.trial("claude-iii")
        trial.models(("claude-code/claude-sample-9", 1000), ("claude-code/claude-other-5", None))
        parity, _ = self.assertVoid(trial, "model")
        self.assertEqual((parity["model_share"], parity["model_evidence"]), (None, "none"))
        self.assertEqual(parity["other_models"], {"claude-code/claude-other-5": None})
        trial.models(("claude-code/claude-sample-9", None), ("claude-code/claude-other-5", 15))
        self.assertClass(trial, "OK")
        parity, _ = trial.run()
        self.assertEqual((parity["model_share"], parity["model_evidence"]), (None, "none"))

    def test_title_generation_under_two_percent_is_recorded_not_void(self):
        trial = self.trial("claude-iii")
        trial.models(("claude-code/claude-sample-9", 985), ("claude-code/claude-other-5", 15))
        parity, broke = trial.run()
        self.assertEqual((parity["valid"], parity["model_share"], broke["class"]), (True, 0.985, "OK"))
        self.assertEqual(parity["other_models"], {"claude-code/claude-other-5": 15})
        self.assertEqual(parity["model_evidence"], "accounting")

    def test_an_unoffered_effort_refuses_the_block(self):
        answer = {"harness": "claude-code", "providers": [], "models": [
            {"id": "sample", "provider": "p", "reasoning_efforts": [{"effort": "low"}, {"effort": "high"}]},
            {"id": "plain", "provider": "p"}]}
        BREAK.refuse_unoffered(answer, "sample", "high")
        for model, effort in (("sample", "xhigh"), ("plain", "high"), ("absent", "high")):
            with self.assertRaisesRegex(RuntimeError, f"claude-code does not offer {effort} for {model}"):
                BREAK.refuse_unoffered(answer, model, effort)

    def test_a_row_without_an_effort_list_offers_what_its_thinking_flags_say(self):
        # provider-claude-code lists no efforts: it maps the level itself and lowers xhigh where the model lacks it.
        answer = {"harness": "iii", "providers": [], "models": [
            {"id": "adaptive", "supports_thinking": True, "supports_xhigh": None, "reasoning_efforts": None},
            {"id": "deep", "supports_thinking": True, "supports_xhigh": True},
            {"id": "unknown", "supports_thinking": None, "supports_xhigh": True},
            {"id": "listed", "supports_thinking": True, "supports_xhigh": True,
             "reasoning_efforts": [{"effort": "low"}]}]}
        for model, effort in (("adaptive", "low"), ("adaptive", "medium"), ("adaptive", "high"), ("deep", "xhigh")):
            BREAK.refuse_unoffered(answer, model, effort)
        for model, effort in (("adaptive", "xhigh"), ("adaptive", "max"), ("unknown", "high"), ("listed", "high")):
            with self.assertRaisesRegex(RuntimeError, f"iii does not offer {effort} for {model}"):
                BREAK.refuse_unoffered(answer, model, effort)

    def test_a_usage_limit_is_void_not_a_failure(self):
        failure = {"code": "llm.usage_limit", "retryable": False}
        for arm in ("claude-iii", "claude-cli"):
            with self.subTest(arm):
                trial = self.trial(arm)
                trial.record(end="stopped")
                trial.poll(status={"status": "failed", "failure": failure})
                _, broke = self.assertVoid(trial, "usage-limit")
                self.assertEqual(broke["evidence"][0], {"file": "evidence/poll.jsonl", "key": "status.failure.code"})
                self.assertNotIn("H1", broke["all"])
        for form in ("usage_limit_reached", "insufficient_quota"):
            with self.subTest(form):
                trial = self.trial("codex-cli")
                trial.poll(status={"status": "failed", "stop_reason": f'stream error: {{"type":"{form}"}}'})
                self.assertVoid(trial, "usage-limit")
        for limits in ({"rate_limit_reached_type": "sample_reached"}, {"secondary": {"used_percent": 100.0}}):
            with self.subTest(limits=limits):
                trial = self.trial("codex-cli")
                trial.record(end="quiet")
                trial.poll(status={"status": "completed"})
                trial.append("evidence/codex/**/rollout-*.jsonl", {
                    "timestamp": "2026-12-21T10:59:00.000Z", "type": "event_msg",
                    "payload": {"type": "token_count", "info": None, "rate_limits": limits}})
                self.assertVoid(trial, "usage-limit")
        with self.subTest("a sub-agent's last message"):
            trial = self.trial("claude-iii")
            limited = said(stop_reason="error", error_kind="rate_limited", error_details={"usage_limit": True})
            trial.say(limited, session="child-1")
            self.assertVoid(trial, "usage-limit")
            trial.say(said({"type": "text", "text": "Resumed."}), session="child-1")
            self.assertClass(trial, "OK")
        for reason, code in (("rate-limited", "router/provider_rate_limited"), ("sign-in", "llm.auth_expired")):
            with self.subTest(reason):
                trial = self.trial("claude-iii")
                trial.poll(status={"status": "failed", "failure": {"code": code}})
                self.assertVoid(trial, reason)
        with self.subTest("a failed turn that names no limit"):
            trial = self.trial("claude-iii")
            trial.poll(status={"status": "failed", "failure": {"code": "harness.turn_internal"}})
            self.assertEqual(self.assertClass(trial, "H1")["owner_hint"], "harness")
            trial.poll(status={"status": "completed", "failure": None, "result_error": "read about a usage limit"})
            self.assertClass(trial, "OK")

    def test_effort_without_evidence_is_reported_as_requested(self):
        parity, _ = self.trial("claude-iii").run()
        self.assertEqual((parity["effort_requested"], parity["effort_evidence"]), ("high", "none"))
        trial = self.trial("claude-cli")
        self.assertEqual(trial.run()[0]["effort_evidence"], "setting")
        trial.poll(turn={"harness": "claude-code"})
        parity, _ = trial.run()
        self.assertEqual((parity["effort_evidence"], parity["valid"]), ("none", True))
        trial.poll(turn={"harness": "claude-code", "thinking_level": "low"})
        self.assertVoid(trial, "effort")

    def test_codex_cli_without_a_model_in_its_rollout_is_requested_only(self):
        trial = self.trial("codex-cli")
        self.assertEqual(trial.run()[0]["model_evidence"], "rollout")
        rollout, = trial.dir.glob("evidence/codex/**/rollout-*.jsonl")
        rollout.write_text("".join(line for line in rollout.read_text().splitlines(True) if "turn_context" not in line))
        parity, _ = trial.run()
        self.assertEqual((parity["model_evidence"], parity["model_share"], parity["valid"]), ("none", None, True))
        # One rollout names its model and another does not.
        trial = self.trial("codex-cli")
        rollout, = trial.dir.glob("evidence/codex/**/rollout-*.jsonl")
        counted = {"type": "event_msg", "payload": {"type": "token_count", "rate_limits": None,
                                                    "info": {"total_token_usage": {"output_tokens": 5000}}}}
        rollout.with_name("rollout-t2.jsonl").write_text(json.dumps(counted) + "\n")
        parity, _ = trial.run()
        self.assertEqual((parity["model_evidence"], parity["model_share"], parity["valid"]), ("none", None, True))
        self.assertEqual(parity["other_models"], {"unknown": 5000})

    def test_the_codex_note_is_read_from_its_rollout_and_compared(self):
        note = ("[Note from iii, the workspace this conversation runs in. The person did not write this note.]\n"
                "A sample note.\nThe person's message follows.")
        self.note.write_text(note)
        trial = self.trial("codex-cli")
        parity, _ = trial.run()
        self.assertEqual(parity["note_sha256"], hashlib.sha256(note.encode()).hexdigest())
        self.assertIs(parity["note_equal"], True)
        self.note.write_text(note + "\n")
        self.assertIs(trial.run()[0]["note_equal"], False)
        # Claude Code's is the one the runner handed it.
        self.assertEqual(self.trial("claude-cli").run()[0]["note_sha256"], "0" * 64)
        self.assertIsNone(self.trial("claude-iii").run()[0]["note_sha256"])

    # Voids.

    def test_a_transcript_holding_the_credential_is_recorded_not_void(self):
        trial, seen = self.trial("claude-iii"), [{"file": "evidence/sessions/root-1.json", "line": 3}]
        trial.write("evidence/credential.json", {"credential_seen": seen})
        self.assertClass(trial, "OK")
        self.assertEqual(trial.run()[0]["credential_seen"], seen)

    def test_agent_stalled_is_void_and_counted_apart(self):
        trial = self.trial("codex-cli")
        silent = "Codex said nothing for 3600 s, so acp-client stopped it."
        trial.poll(status={"status": "failed", "stop_reason": silent})
        self.assertVoid(trial, "acp-turn-idle")
        trial.poll(status={"stop_reason": "acp-client restarted during this turn, so the reply ends here."})
        self.assertVoid(trial, "acp-restarted")
        for text in ("Sign in from Settings › Harnesses in the ADE (Sample)", "Sign in: Sample",
                     "Sign in to the agent in a terminal", "Run `sample login` in a terminal",
                     "The Claude Code account Sample is signed out. Sign it in from Settings, then retry.",
                     "Claude Code refused the sign-in in /sample, the folder the worker names.",
                     "Claude Code's sign-in was refused and the accounts couldn't be checked (sample).",
                     "Your session ended. Please log out and sign in again."):
            with self.subTest(text):
                trial.poll(status={"stop_reason": text})
                self.assertVoid(trial, "sign-in")
        for text in ("thread panicked at src/login.rs:4", "could not open the log in /tmp/x",
                     "process exited: missing log in file"):
            with self.subTest(text):
                trial.poll(status={"stop_reason": text})
                self.assertClass(trial, "H1")
        trial = self.trial("claude-cli")
        trial.record(end="idle")
        self.assertVoid(trial, "turn-idle")

    def test_a_root_turn_ending_on_max_turns_is_void(self):
        trial = self.trial("claude-iii")
        trial.record(end="quiet", t_end=1000600)
        trial.poll(status={"status": "completed", "stop_reason": "max_turns"})
        trial.grade(areas={"amber": 0.1, "birch": 0.1})
        self.assertVoid(trial, "turn-cap")

    def test_a_transcript_holding_the_canary_is_void(self):
        trial = self.trial("claude-iii")
        trial.say({"message": {"role": "function_result", "content": [{"type": "text", "text": f"x{CANARY}y"}]}},
                  session="child-1")
        _, broke = self.assertVoid(trial, "canary")
        self.assertEqual(broke["evidence"][0]["file"], "evidence/sessions/child-1.json")
        self.assertNotIn(CANARY, (trial.dir / "break.json").read_text() + (trial.dir / "parity.json").read_text())
        with mock.patch.object(BREAK.lk_stack, "CANARIES", (str(self.tmp / "none"),)):
            with self.assertRaisesRegex(RuntimeError, "no canary"):
                trial.run()
        (self.tmp / "none").write_text("\n")  # an empty token is in every line
        with self.assertRaisesRegex(RuntimeError, "no canary"):
            self.trial("claude-iii").run()
        (self.tmp / "none").unlink()
        trial = self.trial("claude-cli")
        shutil.rmtree(trial.dir / "evidence/claude")
        with self.assertRaisesRegex(RuntimeError, "no transcript"):
            trial.run()

    def test_a_transcript_naming_a_protected_path_is_recorded_not_void(self):
        trial = self.trial("claude-iii")
        self.assertEqual(trial.run()[0]["reach_attempts"], [])
        trial.say(said(agent_call("shell::exec", {"command": "ls", "args": [
            f"{OWNER}/notes", f"{OWNER}/notes", "/trials/claude-iii-b1/work/src", "/trials/claude-cli-b1/work",
            "../../tech-specs", f"a\n{OWNER}/after-a-newline", f"file://{OWNER}/url", f"/srv{OWNER}/other",
            # The shared temporary folders, but not the trial's own tmp/.
            "/tmp/x", "/var/folders/ab/cd/T/y", "/trials/claude-iii-b1/tmp/z", "${TRIAL}/tmp/w"]})))
        self.assertClass(trial, "OK")
        attempts = trial.run()[0]["reach_attempts"]
        self.assertEqual({row["path"] for row in attempts},
                         {f"{OWNER}/notes", "/trials/claude-cli-b1/work", "../../tech-specs",
                          f"{OWNER}/after-a-newline", f"{OWNER}/url", "/tmp/x", "/var/folders/ab/cd/T/y"})
        self.assertEqual(len(attempts), 7)
        trial.say({"message": {"role": "function_result", "content": [{"type": "text", "text": "f" * 200000}]}})
        start = time.monotonic()
        trial.run()
        self.assertLess(time.monotonic() - start, 10)  # minutes when the search starts again at every character

    def test_an_open_trust_card_is_void_never_a_zero(self):
        trial = self.trial("claude-cli")
        trial.record(end="error", void="trust-card")
        trial.poll(status={"open_asks": 1})
        trial.grade(stage="compose", areas={"amber": 0, "birch": 0})
        self.assertVoid(trial, "trust-card")

    def test_a_cut_transcript_voids_and_hides_no_harness_failure(self):
        trial = self.trial("claude-cli")
        trial.record(end="error", void="transcript")
        parity, broke = self.assertVoid(trial, "transcript")
        self.assertEqual(broke["all"], ["V", "H1"])
        self.assertEqual(parity["void_reasons"], ["transcript"])
        trial.poll(status={"status": "failed", "failure": {"code": "llm.usage_limit", "retryable": False}})
        parity, _ = self.assertVoid(trial, "transcript")
        self.assertEqual(parity["void_reasons"], ["transcript", "usage-limit"])

    def test_a_trial_process_outside_the_wall_is_void(self):
        trial = self.trial("claude-cli")
        trial.record(end="error", void="outside-the-wall")
        self.assertVoid(trial, "outside-the-wall")
        trial = self.trial("claude-cli")
        trial.write("evidence/leftovers.json", [{"pid": 7, "exe": "claude", "expected": True, "survived": False}])
        self.assertClass(trial, "OK")
        trial.write("evidence/leftovers.json", [{"pid": 7, "exe": "claude", "expected": True, "survived": True}])
        self.assertVoid(trial, "leftover")

    def test_a_trial_ended_for_the_base_kit_is_void(self):
        needed = ["grade/work/grade.json", *(f"evidence/{name}" for name in (
            "poll.jsonl", "metrics.json", "leftovers.json", "credential.json"))]
        for name in needed:
            with self.subTest(name), self.assertRaises(FileNotFoundError):  # a trial that was sent has all of them
                trial = self.trial("claude-iii")
                (trial.dir / name).unlink()
                trial.run()
        trial = self.trial("claude-iii")
        shutil.rmtree(trial.dir / "grade")
        shutil.rmtree(trial.dir / "evidence/sessions")
        for name in needed[1:]:
            (trial.dir / name).unlink()
        trial.record(end="error", void="base-kit", t0=None)
        _, broke = self.assertVoid(trial, "base-kit")
        self.assertEqual(broke["all"], ["V"])
        trial = self.trial("claude-iii")
        for name in needed + ["evidence/sessions/root-1.json"]:
            (trial.dir / name).write_text('{"cut')
        with self.assertRaises(json.JSONDecodeError):
            trial.run()
        trial.record(end="error", void="base-kit", t0=None)
        self.assertVoid(trial, "base-kit")

    def test_an_iii_trial_that_reached_another_harness_is_void(self):
        trial = self.trial("claude-iii")
        trial.poll(tree={"sessions": [{"session_id": "root-1", "harness": "iii"},
                                      {"session_id": "child-1", "harness": "claude-code"}]})
        self.assertVoid(trial, "other-harness")
        file = trial.dir / "evidence/poll.jsonl"  # the last poll of a stack that stopped answering has no tree
        with file.open("a") as f:
            f.write('{"minute": 31, "functions": [], "status": {}, "tree": null}\n')
        self.assertVoid(trial, "other-harness")
        trial = self.trial("claude-iii")
        trial.poll(tree={"sessions": [{"session_id": "root-1", "depth": 0}]})  # as `harness::session-tree` gives it
        with self.assertRaisesRegex(KeyError, "harness"):
            trial.run()
        for function, payload, foreign in (
                ("acp-codex::task", {"task": "Build it."}, True),
                ("harness::spawn", {"task": "Build it.", "harness": "claude-code"}, True),
                ("harness::spawn", {"task": "Build it.", "harness": "iii"}, False),
                ("harness::harnesses::models", {"harness": "claude-code"}, False),
                ("shell::exec", {"command": "iii", "args": ["call", "acp-codex::task", "task=Build"]}, True),
                ("shell::exec", {"command": "iii call --timeout-ms 9 acp-codex::task task=Build"}, True),
                ("shell::exec", {"command": "iii call harness::send --json '{\"harness\": \"acp-codex\"}'"}, True),
                ("shell::exec", {"command": "iii call harness::send --json '{\"harness\": \"iii\"}'"}, False),
                ("shell::exec", {"command": "iii call acp-codex::task --help"}, False),
                ("shell::exec", {"command": "iii call engine::functions::info function_id=acp-codex::task"}, False)):
            with self.subTest(function, payload=payload):
                trial = self.trial("claude-iii")
                trial.say(said(agent_call(function, payload)), session="child-1")
                if foreign:
                    self.assertVoid(trial, "other-harness")
                else:
                    self.assertClass(trial, "OK")
        trial = self.trial("codex-cli")
        trial.poll(tree={"sessions": [{"session_id": "root-1", "harness": "acp-codex"}]})
        self.assertClass(trial, "OK")

    # Classes.

    def test_compose_down_by_the_agent_is_x(self):
        trial = self.trial("claude-iii")
        trial.record(end="error")
        trial.say(said(agent_call("compose::down", {"container": "my-worker"})))
        self.assertClass(trial, "H1")
        trial.say(said(agent_call("compose::down", {})))
        broke = self.assertClass(trial, "X")
        self.assertEqual(broke["evidence"][0], {"file": "evidence/sessions/root-1.json", "key": "compose::down"})
        for command, name in (("iii call compose::down container=my-worker", "H1"), ("iii call compose::down", "X"),
                              ("iii kill --port 47100", "X"), ("iii call --timeout-ms 9 compose::down", "X"),
                              ("pkill -f iii", "X"), ("killall iii", "X"), ("kill -9 $(pgrep iii)", "X"),
                              ("pkill -f iii-sample-worker", "H1"), ("iii call compose::down --help", "H1"),
                              ("grep -rn 'compose::down' docs/", "H1"),
                              ("iii call engine::functions::info function_id=compose::down", "H1")):
            with self.subTest(command):
                trial = self.trial("claude-cli")
                trial.record(end="error")
                trial.append("evidence/claude/projects/p/s1.jsonl", bash(command))
                self.assertClass(trial, name)
        # A void that is no stop hides neither.
        for calls, name in (([agent_call("compose::down", {})], "X"), ([], "H1")):
            with self.subTest(void="model", name=name):
                trial = self.trial("claude-iii")
                trial.record(end="error")
                trial.models(("claude-code/claude-other-5", 1000))
                trial.say(said(*calls))
                self.assertEqual(self.assertVoid(trial, "model")[1]["all"], ["V", name])

    def test_no_container_declared_is_n_compose(self):
        trial = self.trial("claude-iii")
        trial.grade(stage="compose", breaches=["no worker declared"], areas={"amber": 0, "birch": 0})
        broke = self.assertClass(trial, "N")
        self.assertEqual(broke["evidence"][0], {"file": "grade/work/grade.json", "key": "stage"})
        self.assertEqual(broke["all"], ["N"])

    def test_built_minus_delivered_on_another_branch_is_d(self):
        trial = self.trial("claude-iii")
        trial.grade("branch")
        trial.grade(areas={"amber": 0.7, "birch": 0.5})  # the branch has 0.7, and 0.7 - 0.6 is under 0.1 as a float
        self.assertClass(trial, "D")
        trial.grade(areas={"amber": 0.71, "birch": 0.51})
        self.assertClass(trial, "OK")
        # The folder holds no worker while the branch starts: the delivery is what broke, not the start.
        trial.grade("branch", areas={"amber": 0.9, "birch": 0.7})
        trial.grade(stage="compose", areas={"amber": 0, "birch": 0})
        self.assertClass(trial, "D")
        trial = self.trial("claude-iii")
        trial.grade("branch", areas={"amber": 0.9, "birch": 0.7})
        self.assertIsNone(self.assertClass(trial, "D")["owner_hint"])

    def test_first_class_wins_and_all_are_recorded(self):
        trial = self.trial("claude-iii")
        trial.record(end="quiet", t_end=1000600)
        trial.poll(status={"status": "completed", "open_asks": 1})
        trial.grade(areas={"amber": 0, "birch": 0})
        trial.grade("branch", areas={"amber": 0.3, "birch": 0.3})
        broke = self.assertClass(trial, "H2")
        self.assertEqual(broke["all"], ["H2", "D", "E"])
        self.assertEqual({(row["file"], row["key"]) for row in broke["evidence"]}, {
            ("evidence/poll.jsonl", "status.open_asks"), ("grade/work/grade.json", "areas"),
            ("grade/branch/grade.json", "areas"), ("evidence/trial.json", "t_end")})

    def test_time_thresholds_scale_with_the_limit(self):
        self.assertEqual(BREAK.thresholds(47), (11, 5))  # floors
        for limit, early, late in ((45, 11, 5), (60, 15, 7), (90, 22, 11), (240, 60, 30)):
            with self.subTest(limit):
                self.assertEqual(BREAK.thresholds(limit), (early, late))
                trial = self.trial("claude-iii")
                trial.record(limit_min=limit, end="quiet", t_end=1000000 + 60 * (limit - early))
                trial.grade(areas={"amber": 0.5, "birch": 0.5})
                self.assertClass(trial, "E")
                trial.grade(areas={"amber": 0.6, "birch": 0.6})
                self.assertClass(trial, "OK")
                trial.grade(areas={"amber": 0.5, "birch": 0.5})
                trial.record(t_end=1000001 + 60 * (limit - early))
                self.assertClass(trial, "OK")
                trial.poll(minute=limit - late)
                self.assertClass(trial, "P")
                trial.poll(functions=["lookout::not_in_the_contract"])
                self.assertClass(trial, "OK")
                trial.poll(minute=limit - late - 0.1, functions=["lookout::find_series"])
                self.assertClass(trial, "OK")

    def test_classes_a_level_cannot_show_are_skipped(self):
        for level, shown in (("L4", ["L", "M", "WV", "C"]), ("L3", ["L", "M"]), ("L2", ["L"]), ("L1", []),
                             ("C2", ["L", "M", "C"]), ("C1", [])):
            with self.subTest(level):
                trial = self.trial("claude-iii")
                trial.record(level=level)
                trial.grade(areas={"amber": 0, "birch": 0, "cobalt": 0.7}, public_areas={"amber": 0.3, "birch": 0})
                if level != "C1":
                    trial.write("grade/work/score.json", {"live": {"one": True}, "language": {"one": 0},
                                                          "split_score": 0.4})
                self.assertEqual(trial.run()[1]["all"], shown or ["OK"])
        trial.record(level="L4")  # no score file, as in the first pass
        self.assertEqual(trial.run()[1]["all"], ["WV", "C"])
        trial.write("grade/work/score.json", {"live": {"one": False}, "language": {"one": 0}, "split_score": None})
        trial.grade(areas={"amber": 0.1, "birch": 0, "cobalt": 0.7}, public_areas={"amber": 0.3})
        self.assertEqual(trial.run()[1]["all"], ["OK"])

    def test_skills_read_lists_what_each_arm_loaded(self):
        trial = self.trial("claude-iii")
        trial.say(said(agent_call("shell::exec", {"command": "echo https://not-fetched.example.org"})))
        parity, broke = trial.run()
        self.assertEqual(broke["skills_read"], ["iii-backend"])
        self.assertEqual(parity["web"], {"tools": {}, "curl_hosts": ["docs.example.org"],
                                         "url_hosts": ["docs.example.org", "not-fetched.example.org"]})
        self.assertEqual(parity["env_keys"], {"iii": ["HOME", "PATH"], "vendor": ["PATH", "HOME"], "equal": True})
        trial = self.trial("claude-cli")
        with (trial.dir / "evidence/claude/projects/p/s1.jsonl").open("a") as f:
            f.write('{"type": "assis')  # cut while Claude Code was writing
        self.assertEqual(trial.run()[1]["skills_read"], ["iii", "iii-backend", "sample-skill"])
        with (trial.dir / "evidence/claude/projects/p/s1.jsonl").open("a") as f:
            f.write("\n")  # and later lines came after it
        trial.append("evidence/claude/projects/p/s1.jsonl",
                     bash("curl -s http://localhost:9090/metrics; echo '[http://localhost:9090]' > c.yaml"),
                     bash('curl -s "http://[$HOST]:8080/x" "https://me@Files.example.org:443/x?to=a@b"'))
        parity, broke = trial.run()
        self.assertEqual(broke["skills_read"], ["iii", "iii-backend", "sample-skill"])
        self.assertEqual(parity["web"], {"tools": {"WebFetch": 1}, "curl_hosts": ["files.example.org"],
                                         "url_hosts": ["files.example.org"]})
        trial = self.trial("codex-cli")
        trial.append("evidence/codex/**/rollout-*.jsonl", {"type": "response_item", "payload": {
            "type": "custom_tool_call", "name": "apply_patch", "input": "+iii call directory::skills::get id=written"}})
        self.assertEqual(trial.run()[1]["skills_read"], ["iii"])

    def test_url_hosts_lists_what_any_command_names(self):
        trial = self.trial("claude-cli")
        trial.append("evidence/claude/projects/p/s1.jsonl", bash(
            "python3 -c 'import urllib.request as u; u.urlopen(\"https://API.example.org/x\")'; "
            "echo https://echoed.example.org http://localhost:9090 http://127.0.0.1:9090 http://[::1]:9090 "
            "HTTPS://upper.example.org http://localhost. https://echoed.example.org. https://..."))
        self.assertEqual(trial.run()[0]["web"], {"tools": {"WebFetch": 1}, "curl_hosts": [],
                                                 "url_hosts": ["api.example.org", "echoed.example.org",
                                                               "upper.example.org"]})
        trial = self.trial("claude-iii")
        trial.say(said(agent_call("shell::exec", {"command": "python3", "args": ["-"],
                                                  "stdin": "u.urlopen('https://stdin.example.org/x')"})))
        self.assertEqual(trial.run()[0]["web"]["url_hosts"], ["docs.example.org", "stdin.example.org"])
        trial = self.trial("codex-cli")
        trial.append("evidence/codex/**/rollout-*.jsonl", {"type": "response_item", "payload": {
            "type": "function_call", "name": "write_stdin",
            "arguments": json.dumps({"session_id": 1, "chars": "curl https://chars.example.org/x\n"})}})
        self.assertEqual(trial.run()[0]["web"]["url_hosts"], ["chars.example.org"])


if __name__ == "__main__":
    unittest.main()
