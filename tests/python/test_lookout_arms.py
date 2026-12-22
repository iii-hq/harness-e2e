import base64
import hashlib
import importlib.util
import json
import os
import re
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

import yaml

ROOT = Path(__file__).resolve().parents[2]


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/lookout/{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


ARMS = load("lk_arms")
SIGNIN, STACK = ARMS.lk_signin, ARMS.lk_stack
SIX = ("claude-cli", "claude-iii", "claude-kit", "codex-cli", "codex-iii", "codex-kit")
MODEL = {"claude": "claude-opus-5-5", "codex": "gpt-6.2-sol"}
KIT_WORKERS = {"workflow", "kanban", "fp", "github"}
URL = "ws://127.0.0.1:47100"
CLAUDE, REFRESH, ID = "invented-claude-access", "invented-codex-refresh", "invented-codex-id"
MESSAGE = 'Build it.\n\n"Quotes", $HOME, é and a last line without a break'


def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()


def front(text):
    return yaml.safe_load(text.split("---\n")[1])


class LookoutArms(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = os.path.realpath(tmp.name)
        self.cred, self.tool = Path(self.tmp, "store"), Path(self.tmp, "toolchain")
        self.trust = Path(self.tmp, "claude-trust.json")
        self.trust.write_text(json.dumps({"invented": {"<FOLDER>": {"trusted": True}}}))
        (self.cred / "codex-home").mkdir(parents=True)
        for target, key, value in ((STACK, "CRED", str(self.cred)), (STACK, "T", str(self.tool)),
                                   (ARMS, "TRUST", self.trust)):
            self.patch(mock.patch.object(target, key, value))
        (self.cred / "claude-token").write_text(CLAUDE + "\n")
        self.codex_login(time.time() + 86400)

    def patch(self, patch):
        self.addCleanup(patch.stop)
        return patch.start()

    def codex_login(self, exp):
        claims = base64.urlsafe_b64encode(json.dumps({"exp": exp}).encode()).decode().rstrip("=")
        self.access = f"head.{claims}.sign"
        (self.cred / "codex-home/auth.json").write_text(json.dumps({"auth_mode": "chatgpt", "tokens": {
            "id_token": ID, "access_token": self.access, "refresh_token": REFRESH, "account_id": "acct"}}))

    def trial(self, name):
        trial = f"{self.tmp}/trials/{name}"
        for folder in ("work", "home"):
            os.makedirs(f"{trial}/{folder}", exist_ok=True)
        return trial

    def stack(self, arm):
        """The containers of the arm's compose file, and what each reads as its configuration."""
        path = ARMS.stack(arm, 47100, self.trial(arm))
        compose = yaml.safe_load(Path(path).read_text())
        self.assertEqual(compose["engine"], {"url": URL})
        containers = compose["containers"]
        config = {name: c.get("config_override") for name, c in containers.items()}
        # provider-claude-code reads `config.yaml` in its working folder and never the configuration service.
        if "provider-claude-code" in containers:
            self.assertIsNone(config["provider-claude-code"])
            folder = Path(path).parent / containers["provider-claude-code"]["working_dir"]
            config["provider-claude-code"] = yaml.safe_load((folder / "config.yaml").read_text())
        return containers, config

    def send(self, arm, **more):
        return ARMS.send_payload(arm, "s_1", MESSAGE, MODEL[arm.split("-")[0]], "high", "/trial/work", **more)

    def files(self, trial):
        return {str(p.relative_to(trial)): p.read_text() for p in Path(trial).rglob("*") if p.is_file()}

    # The sends

    def test_every_arm_sends_the_same_message_bytes(self):
        self.assertEqual(ARMS.ARMS, SIX)
        self.assertEqual({self.send(arm)["message"].encode() for arm in SIX}, {MESSAGE.encode()})

    def test_each_iii_arm_names_its_profile_and_a_vendor_arm_none(self):
        self.assertEqual({arm: self.send(arm)["options"].get("agent") for arm in SIX},
                         {"claude-cli": None, "claude-iii": "default", "claude-kit": "lookout-kit",
                          "codex-cli": None, "codex-iii": "default", "codex-kit": "lookout-kit"})
        for arm in SIX:
            self.assertNotIn("args:", self.send(arm)["message"])

    def test_the_kit_profile_holds_the_three_args(self):
        text = (ROOT / "scripts/lookout/agents/lookout-kit.md").read_text()
        self.assertEqual(front(text)["extends"], "workflow")
        self.assertEqual(text.split("---\n")[2],
                         "This session runs unattended. Nobody answers: do not wait for a human.\n"
                         "Run every goal with `runs=on models=own finish=keep`.\n")

    def test_vendor_payload_is_the_task_payload_plus_thinking_level(self):
        for arm, harness in (("claude-cli", "claude-code"), ("codex-cli", "acp-codex")):
            sent = self.send(arm)
            self.assertEqual(sent["idempotency_key"], self.send(arm)["idempotency_key"])
            self.assertTrue(sent.pop("idempotency_key"))
            self.assertEqual(sent, {"harness": harness, "session_id": "s_1", "message": MESSAGE,
                                    "model": MODEL[arm.split("-")[0]],
                                    "options": {"thinking_level": "high",
                                                "metadata": {"fs_scope": {"root": "/trial/work"}}}})

    def test_iii_arms_deny_ask_and_secrets(self):
        rest = ["auth::*", "provider::*::auth::*", "secrets::*"]
        for arm in SIX:
            got = self.send(arm)["options"].get("functions")
            if arm.endswith("-cli"):
                self.assertIsNone(got)
            else:
                self.assertEqual(got, {"allow": ["*"], "deny": ["harness::ask", *rest]})
                self.assertEqual(self.send(arm, allow_ask=True)["options"]["functions"]["deny"], rest)

    def test_iii_sends_carry_max_turns_and_the_effort(self):
        for arm in SIX:
            options = self.send(arm)["options"]
            self.assertEqual(options["thinking_level"], "high")
            self.assertEqual(options["metadata"], {"fs_scope": {"root": "/trial/work"}})
            self.assertEqual(options.get("max_turns"), None if arm.endswith("-cli") else 100000)

    def test_each_arm_sends_its_own_id_for_its_family_model(self):
        table = {f: {"invented": {"api_id": f"{f}-api", "cli": f"{f}-cli", "iii": f"{f}-iii"}} for f in MODEL}
        file = Path(self.tmp, "models.json")
        file.write_text(json.dumps(table))
        with mock.patch.object(ARMS, "MODELS", file):
            for arm in SIX:
                family, kind = arm.split("-")
                sent = ARMS.send_payload(arm, "s_1", MESSAGE, "invented", "high", "/w")
                self.assertEqual(sent["model"], f"{family}-{'cli' if kind == 'cli' else 'iii'}")
                self.assertEqual(sent.get("provider"), None if kind == "cli" else SIGNIN.PROVIDERS[family])
        real = json.loads(ARMS.MODELS.read_text())
        self.assertEqual({f: set(models) for f, models in real.items()}, {f: {m} for f, m in MODEL.items()})
        for family, prefix in (("claude", "claude-code/"), ("codex", "codex/")):
            entry = real[family][MODEL[family]]
            self.assertEqual(set(entry), {"api_id", "cli", "iii"})
            self.assertEqual(entry["iii"], prefix + entry["api_id"])

    # The stacks

    def test_codex_entry_env_and_claude_settings_env_equal_stack_env_on_toolchain_keys(self):
        entry = self.stack("codex-cli")[1]["acp-client"]["agents"]["codex"]["env"]
        trial = self.trial("codex-cli")
        self.assertEqual(json.loads(entry.pop("CODEX_CONFIG")),
                         {"shell_environment_policy": {"set": {"III_URL": URL}}})
        self.assertEqual(entry, {**STACK.env_map(trial), "CODEX_HOME": f"{trial}/cred/openai-codex",
                                 "CODEX_PATH": f"{self.tool}/bin/codex"})
        trial = self.trial("claude-cli")
        SIGNIN.credential("claude", trial)
        ARMS.claude_home(trial, "s_1", URL)
        env = json.loads(Path(trial, "cred/claude-code/settings.json").read_text())["env"]
        self.assertEqual({k: env.get(k) for k in STACK.env_map(trial)}, STACK.env_map(trial))

    def test_stacks_differ_only_in_the_listed_workers(self):
        def plain(arm):
            containers, config = self.stack(arm)
            return {name: json.dumps([c, config[name]]).replace(self.trial(arm), "<TRIAL>")
                    for name, c in containers.items()}

        by_arm = {arm: plain(arm) for arm in SIX}
        for arm, containers in by_arm.items():
            self.assertIn("secrets", containers)
            self.assertFalse(set(containers) & {"provider-anthropic", "provider-openai", "tmux", "ade", "judge"})
            if not arm.endswith("-kit"):
                self.assertFalse(set(containers) & {"workflow", "fp"})
            for name, c in self.stack(arm)[0].items():
                self.assertEqual(c["worker"], f"package://{name}")
                self.assertRegex(c["version"], r"^\d+\.\d+\.\d+$")

        def extra(one, other):
            """What `one` has beside `other`; every container both have is the same."""
            shared = {k: v for k, v in by_arm[one].items() if k in by_arm[other]}
            self.assertEqual(shared, by_arm[other])
            return set(by_arm[one]) - set(by_arm[other])

        self.assertEqual(extra("codex-cli", "codex-iii"), {"acp-client"})
        for family in MODEL:
            self.assertEqual(extra(f"{family}-kit", f"{family}-iii"), KIT_WORKERS)
        published = set(yaml.safe_load((ROOT / "stacks/workflow.yaml").read_text())["containers"])
        self.assertEqual({w for w in published - set(by_arm["claude-iii"])
                          if w != "harness-e2e" and not w.startswith("provider-")}, KIT_WORKERS)
        provider = "provider-claude-code"
        self.assertEqual({k for k, v in by_arm["claude-cli"].items() if v != by_arm["claude-iii"].get(k)}, {provider})
        self.assertEqual(set(by_arm["claude-cli"]), set(by_arm["claude-iii"]))
        cli, iii = (self.stack(arm) for arm in ("claude-cli", "claude-iii"))
        self.assertEqual(set(cli[1][provider]), {"harness"})
        self.assertEqual(json.dumps(cli[0][provider]).replace("claude-cli", "claude-iii"), json.dumps(iii[0][provider]))
        differ = dict(set(by_arm["claude-iii"].items()) ^ set(by_arm["codex-iii"].items()))
        self.assertEqual(set(differ), {provider, "provider-openai-codex"})

    def test_a_kit_stack_turns_the_workers_generic_guidance_off(self):
        for family in MODEL:
            self.assertEqual(self.stack(f"{family}-kit")[1]["workflow"], {"inject_guidance": False})

    def test_no_stack_names_the_claude_acp_adapter(self):
        for arm in SIX:
            texts = [Path(ARMS.stack(arm, 47100, self.trial(arm))).read_text(),
                     (ROOT / f"scripts/lookout/stacks/{arm}.yaml").read_text()]
            for name in ("claude-agent-acp", "claude-code-acp", "CLAUDE_CODE_EXECUTABLE"):
                self.assertNotIn(name, "".join(texts))

    def test_an_iii_claude_stack_turns_the_chat_harness_off(self):
        for arm in ("claude-iii", "claude-kit"):
            containers, config = self.stack(arm)
            self.assertEqual(config["provider-claude-code"], {"harness": {"enabled": False}})
            self.assertEqual(containers["provider-claude-code"]["environment"],
                             {"CLAUDE_CONFIG_DIR": f"{self.trial(arm)}/cred/claude-code"})

    def test_claude_cli_gets_the_note_the_settings_env_and_a_trust_record(self):
        trial = self.trial("claude-cli")
        harness = self.stack("claude-cli")[1]["provider-claude-code"]["harness"]
        flag, note = harness.pop("claude_args")
        self.assertEqual((flag, note.encode()),
                         ("--append-system-prompt", (ROOT / "scripts/lookout/iii-note.txt").read_bytes()))
        self.assertIn("nothing for 3600000 ms, so keep `--timeout-ms` at most 1800000 and", note)
        port = harness.pop("proxy_port")
        self.assertIn(port, STACK.PORTS)
        self.assertNotEqual(port, 47100)
        self.assertEqual(harness, {"enabled": True, "claude": f"{self.tool}/bin/claude",
                                   "config_dir": f"{trial}/cred/claude-code",
                                   "state_dir": f"{trial}/stack/claude-code-state"})
        SIGNIN.credential("claude", trial)
        folder = Path(trial, "cred/claude-code")
        (folder / ".claude.json").write_text('{"kept": 1}')
        ARMS.claude_home(trial, "s_1", URL)
        settings = json.loads((folder / "settings.json").read_text())
        self.assertEqual(settings, {"env": {**STACK.env_map(trial), "III_URL": URL, "III_SESSION_ID": "s_1",
                                            "III_HARNESS_ID": "claude-code"},
                                    "permissions": {"deny": ["AskUserQuestion"]}})
        self.assertEqual(json.loads((folder / ".claude.json").read_text()),
                         {"kept": 1, "invented": {f"{trial}/work": {"trusted": True}}})
        ARMS.claude_home(trial, "s_1", URL, token_in_env=True)
        self.assertEqual(json.loads((folder / "settings.json").read_text())["env"],
                         {**settings["env"], "CLAUDE_CODE_OAUTH_TOKEN": CLAUDE})

    def test_a_missing_trust_fixture_names_the_capture(self):
        self.trust.unlink()
        trial = self.trial("claude-cli")
        SIGNIN.credential("claude", trial)
        with self.assertRaisesRegex(RuntimeError, "claude-trust.json.*capture"):
            ARMS.claude_home(trial, "s_1", URL)

    def test_the_codex_entry_runs_with_its_sandbox_off(self):
        config = self.stack("codex-cli")[1]["acp-client"]
        entry = config.pop("agents")["codex"]
        entry.pop("env")
        self.assertEqual(entry, {"name": "Codex", "command": "codex-acp", "args": [], "mode": "agent-full-access"})
        self.assertEqual(config, {"turn_idle_timeout_s": 3600, "idle_timeout_s": 3600, "auto_allow": True,
                                  "iii_cli": True, "auto_detect": False, "login_shell_path": False})
        trial = self.trial("codex-cli")
        SIGNIN.credential("codex", trial)
        self.assertEqual(Path(trial, "cred/openai-codex/config.toml").read_text(),
                         'sandbox_mode = "danger-full-access"\napproval_policy = "never"\n')

    def test_every_stack_turns_the_kit_skill_copies_off(self):
        for arm in SIX:
            config = self.stack(arm)[1]
            self.assertEqual(config["iii-directory"], {"claude_skills_folder": None, "kit_agents_skills_folder": None})
            self.assertEqual(config["harness"], {"filesystem_boundary": "workspace", "default_max_turns": 100000})
            self.assertEqual(config["ide"], {"env": {"inherit": True, "allow": [
                "PATH", "HOME", "LANG", "LC_ALL", "TERM", "III_URL"]}})
            self.assertNotIn("auto_download", json.dumps(config))

    def test_the_lock_is_copied_when_it_exists(self):
        stacks = Path(self.tmp, "stacks")
        stacks.mkdir()
        (stacks / "claude-iii.yaml").write_text((ROOT / "scripts/lookout/stacks/claude-iii.yaml").read_text())
        with mock.patch.object(ARMS, "STACKS", stacks):
            path = Path(ARMS.stack("claude-iii", 47100, self.trial("one")))
            self.assertFalse(path.with_suffix(".lock").exists())
            (stacks / "claude-iii.lock").write_text("version: 1\n")
            path = Path(ARMS.stack("claude-iii", 47100, self.trial("two")))
            self.assertEqual(path.with_suffix(".lock").read_text(), "version: 1\n")

    # The kits

    def kit(self, trial, name, version, files):
        """Installs `files` beside the trial's compose file as iii-directory does: the lock comes last."""
        folder = Path(trial, "stack")
        for path, text in files.items():
            (folder / path).parent.mkdir(parents=True, exist_ok=True)
            (folder / path).write_text(text)
        lock = folder / "kits.lock"
        kits = yaml.safe_load(lock.read_text())["kits"] if lock.exists() else {}
        kits[name] = {"requested": "latest", "version": version, "installed_at": "2026-12-21T00:00:00Z",
                      "files": {path: {"sha256": digest(text)} for path, text in files.items()}}
        lock.write_text("# kits.lock\n" + yaml.safe_dump({"version": 1, "kits": kits}))

    def serve(self, trial, version):
        files = {"agents/workflow.md": "---\nname: W\nreasoning_effort: medium\nfunctions:\n  - a::b\n---\nBody\n---\nmore\n",
                 "agents/workflow-ask.md": "---\nname: Ask\nhidden: true\n---\nreasoning_effort: low\n",
                 "skills/iii/workflow/one.md": "---\nname: S\n---\nskill\n"}

        def call(port, function, payload, timeout_ms=30000):
            self.calls.append((port, function, payload, timeout_ms))
            self.kit(trial, "iii/workflow", version, files)
            return {"status": "applied", "kit": "iii/workflow", "message": "Installed."}

        self.calls = []
        self.patch(mock.patch.object(STACK, "call", call))
        return files

    def test_kit_profiles_get_the_arm_effort_and_digests(self):
        trial = self.trial("claude-kit")
        self.kit(trial, "iii/base", "0.1.1", {"agents/default.md": "---\nname: Default\n---\nDefault\n"})
        files = self.serve(trial, "0.2.7")
        ARMS.install_kit(47100, trial)
        self.assertEqual(self.calls, [(47100, "directory::download-kit",
                                       {"kit": "iii/workflow@0.2.7", "apply": True}, 1200000)])
        folder = Path(trial, "stack")
        after = {path: (folder / path).read_text() for path in files}
        for path in ("agents/workflow.md", "agents/workflow-ask.md"):
            head, body = re.match(r"---\n(.*?)---\n(.*)", after[path], re.S).groups()
            self.assertTrue(head.endswith("\nreasoning_effort: high\n"), head)
            self.assertEqual(head.count("reasoning_effort"), 1)
            self.assertEqual({**front(files[path]), "reasoning_effort": "high"}, front(after[path]))
            self.assertEqual(body, files[path].split("---\n", 2)[2])
        self.assertEqual(json.loads((folder / "kit-digests.json").read_text()), {
            "version": "0.2.7",
            "files": {path: {"before": digest(files[path]), "after": digest(after[path])} for path in files}})
        self.assertEqual(after["skills/iii/workflow/one.md"], files["skills/iii/workflow/one.md"])
        self.assertEqual((folder / "agents/default.md").read_text(), "---\nname: Default\n---\nDefault\n")
        self.assertEqual((folder / "agents/lookout-kit.md").read_bytes(),
                         (ROOT / "scripts/lookout/agents/lookout-kit.md").read_bytes())

    def test_install_kit_refuses_another_version(self):
        trial = self.trial("claude-kit")
        files = self.serve(trial, "0.2.8")
        with self.assertRaisesRegex(RuntimeError, "0.2.8"):
            ARMS.install_kit(47100, trial)
        self.assertEqual({p: Path(trial, "stack", p).read_text() for p in files}, files)
        self.assertFalse(Path(trial, "stack/kit-digests.json").exists())
        # A plan that waits for a review installed nothing.
        trial = self.trial("codex-kit")
        os.mkdir(f"{trial}/stack")
        with mock.patch.object(STACK, "call", lambda *a, **k: {"status": "planned", "message": "needs review"}):
            with self.assertRaisesRegex(RuntimeError, "needs review"):
                ARMS.install_kit(47100, trial)

    def test_base_kit_returns_the_version_and_digests_of_the_lock(self):
        trial = self.trial("claude-iii")
        ARMS.stack("claude-iii", 47100, trial)
        files = {"agents/default.md": "Default\n", "skills/iii/base/claude-code/iii-backend/SKILL.md": "Skill\n"}
        waits = []

        def sleep(seconds):
            waits.append(seconds)
            if len(waits) == 1:
                self.kit(trial, "acme/other", "1.0.0", {})
            else:
                self.kit(trial, "iii/base", "0.1.1", files)

        with mock.patch.object(ARMS.time, "sleep", sleep):
            got = ARMS.base_kit(trial)
        self.assertEqual(got, {"version": "0.1.1", "files": {path: digest(text) for path, text in files.items()}})
        self.assertEqual(len(waits), 2)

    def test_base_kit_raises_when_the_lock_never_lists_it_or_the_profile_differs(self):
        trial = self.trial("claude-iii")
        os.mkdir(f"{trial}/stack")
        with self.assertRaises(ARMS.BaseKitMissing):
            ARMS.base_kit(trial, timeout_s=0)
        self.kit(trial, "acme/other", "1.0.0", {})
        with self.assertRaises(ARMS.BaseKitMissing):
            ARMS.base_kit(trial, timeout_s=0)
        self.kit(trial, "iii/base", "0.1.1", {})
        with self.assertRaisesRegex(ARMS.BaseKitMissing, "default.md"):
            ARMS.base_kit(trial, timeout_s=0)
        self.kit(trial, "iii/base", "0.1.1", {"agents/default.md": "Default\n"})
        ARMS.base_kit(trial, timeout_s=0)
        for change in (lambda p: p.write_text("in the way\n"), Path.unlink):
            change(Path(trial, "stack/agents/default.md"))
            with self.assertRaisesRegex(ARMS.BaseKitMissing, "default.md"):
                ARMS.base_kit(trial, timeout_s=0)

    # The credentials

    def test_no_credential_is_in_the_launcher_environment(self):
        names = ("CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_ACCESS_TOKEN", "CODEX_ACCESS_TOKEN", "ANTHROPIC_API_KEY",
                 "OPENAI_API_KEY")
        self.patch(mock.patch.dict(os.environ, {name: "invented-from-the-shell" for name in names}))
        before = dict(os.environ)
        for arm in SIX:
            trial = self.trial(arm)
            SIGNIN.credential(arm.split("-")[0], trial)
            compose = Path(ARMS.stack(arm, 47100, trial)).read_text()
            started = json.dumps(STACK.env_map(trial)) + compose
            for secret in (*names, "invented-from-the-shell", CLAUDE, self.access, REFRESH, ID):
                self.assertNotIn(secret, started)
        self.assertEqual(dict(os.environ), before)

    def test_a_refresh_token_enters_only_a_codex_cli_trial_and_moves_back(self):
        def holds(trial):
            return {name for name, text in self.files(trial).items() if REFRESH in text or ID in text}

        login = (self.cred / "codex-home/auth.json").read_text()
        for arm in SIX:
            trial = self.trial(arm)
            SIGNIN.credential(arm.split("-")[0], trial)
            ARMS.stack(arm, 47100, trial)
            if arm == "claude-cli":
                ARMS.claude_home(trial, "s_1", URL, token_in_env=True)
            self.assertEqual(holds(trial), set(), arm)
        trial = self.trial("fallback")
        SIGNIN.credential("codex", trial, move_codex_login=True)
        ARMS.stack("codex-cli", 47100, trial)
        self.assertEqual(holds(trial), {"cred/openai-codex/auth.json"})
        with self.assertRaisesRegex(RuntimeError, "fallback"):
            SIGNIN.credential("codex", self.trial("next"))
        SIGNIN.give_back(trial)
        self.assertEqual(holds(trial), set())
        self.assertEqual((self.cred / "codex-home/auth.json").read_text(), login)

    def test_a_codex_token_that_would_not_outlast_the_trial_is_refused(self):
        self.codex_login(time.time() + 74 * 60)
        with self.assertRaisesRegex(ValueError, "sign in again"):
            SIGNIN.credential("codex", self.trial("codex-iii"), limit_min=45)
        self.codex_login(time.time() + 76 * 60)
        SIGNIN.credential("codex", self.trial("codex-iii"), limit_min=45)

    # The live switches

    def test_skip_permissions_turns_the_one_chat_setting_on(self):
        with mock.patch.object(STACK, "call") as call:
            ARMS.skip_permissions(47100)
        call.assert_called_once_with(47100, "harness::chat-settings::set",
                                     {"patch": {"claude_code": {"skip_permissions": True}}})

    def test_unwalled_returns_every_process_the_wall_does_not_hold(self):
        asked, answers = [], {1: 1, 2: 0, 3: -1}  # denied, allowed, an error

        def check(pid, operation, kind, path):
            asked.append((operation, kind, path.value))
            return answers[pid]

        canary = Path(self.tmp, "CANARY")
        canary.write_text("invented")
        link = Path(self.tmp, "link")
        link.symlink_to(canary)
        with mock.patch.object(ARMS.sys, "platform", "darwin"), mock.patch.object(ARMS.ctypes, "CDLL") as lib:
            lib.return_value.sandbox_check = check = mock.Mock(side_effect=check)
            self.assertEqual(ARMS.unwalled([1, 2, 3], str(link)), [2, 3])
        # SANDBOX_FILTER_PATH | SANDBOX_CHECK_NO_REPORT, and the resolved path, as Seatbelt matches it.
        self.assertEqual(set(asked), {(b"file-read-data", 0x40000001, str(canary).encode())})
        self.assertEqual(len(check.argtypes), 3)  # the path is variadic, passed otherwise on Apple silicon
        with mock.patch.object(ARMS.sys, "platform", "linux"), self.assertRaises(RuntimeError):
            ARMS.unwalled([1], str(canary))


if __name__ == "__main__":
    unittest.main()
