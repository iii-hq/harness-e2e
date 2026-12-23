import base64
import contextlib
import importlib.util
import io
import json
import os
import re
import signal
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


REACH, SIGNIN = load("lk_reach"), load("lk_signin")
CLAUDE, REFRESH, ID = "invented-claude-access", "invented-codex-refresh", "invented-codex-id"


def jwt(**claims):
    return f"head.{base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip('=')}.sign"


class LookoutSignin(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = os.path.realpath(tmp.name)
        self.cred, self.tool, self.trial = (Path(self.tmp, n) for n in ("store", "toolchain", "trial"))
        for folder in (self.cred / "codex-home", self.tool / "bin", self.trial / "work"):
            os.makedirs(folder)
        # The wall's own command is found in the runner's PATH, not in the trial's.
        for patch in (mock.patch.dict(os.environ, PATH=f"{self.tool}/bin:/usr/bin:/bin"),
                      *(mock.patch.object(SIGNIN.lk_stack, key, value) for key, value in (
                          ("CRED", str(self.cred)), ("T", str(self.tool)), ("listeners", lambda: [])))):
            patch.start()
            self.addCleanup(patch.stop)
        self.out = io.StringIO()
        for redirect in (contextlib.redirect_stdout, contextlib.redirect_stderr):
            ctx = redirect(self.out)
            ctx.__enter__()
            self.addCleanup(ctx.__exit__, None, None, None)
        (self.cred / "claude-token").write_text(CLAUDE + "\n")
        self.codex_login(exp=time.time() + 86400)

    def codex_login(self, **claims):
        self.access = jwt(**claims)
        self.login = json.dumps({"auth_mode": "chatgpt", "OPENAI_API_KEY": None, "tokens": {
            "id_token": ID, "access_token": self.access, "refresh_token": REFRESH, "account_id": "acct"}})
        (self.cred / "codex-home/auth.json").write_text(self.login)

    def fake(self, name, body):
        path = self.tool / "bin" / name
        path.write_text(f"#!/bin/sh\n{body}")
        path.chmod(0o755)

    def files(self):
        base = self.trial / "cred"
        return {str(p.relative_to(base)): p.read_text() for p in base.rglob("*") if p.is_file()}

    def assert_no_token(self, text):
        for token in (CLAUDE, self.access, REFRESH, ID):
            self.assertNotIn(token, text)

    def test_evidence_and_output_never_hold_a_token(self):
        for n, args in enumerate((("claude", {}), ("codex", {}), ("codex", {"move_codex_login": True}))):
            trial = Path(self.tmp, f"trial-{n}")
            trial.mkdir()
            evidence = SIGNIN.credential(args[0], str(trial), **args[1])
            self.assertEqual(set(evidence), {"provider", "source", "expires_at"})
            self.assert_no_token(json.dumps(evidence) + self.out.getvalue())

    def test_claude_trial_gets_the_access_token_and_nothing_else(self):
        SIGNIN.credential("claude", str(self.trial))
        self.assertEqual({k: json.loads(v) for k, v in self.files().items()},
                         {"claude-code/.credentials.json": {"claudeAiOauth": {"accessToken": CLAUDE}}})

    def test_claude_stated_expiry_is_written_and_recorded(self):
        (self.cred / "claude-token").write_text(f"{CLAUDE}\n2099-01-01\n")
        evidence = SIGNIN.credential("claude", str(self.trial))
        self.assertEqual(evidence["expires_at"], "2099-01-01T00:00:00+00:00")
        login = json.loads(self.files()["claude-code/.credentials.json"])
        self.assertEqual(login["claudeAiOauth"]["expiresAt"], 4070908800000)

    def test_codex_trial_never_gets_a_refresh_token(self):
        SIGNIN.credential("codex", str(self.trial))
        files = self.files()
        self.assertEqual(set(files), {"openai-codex/auth.json", "openai-codex/config.toml"})
        self.assertEqual(json.loads(files["openai-codex/auth.json"]),
                         {"auth_mode": "chatgpt", "tokens": {"access_token": self.access, "account_id": "acct"}})
        self.assertEqual(files["openai-codex/config.toml"],
                         'sandbox_mode = "danger-full-access"\napproval_policy = "never"\n\n[features]\napps = false\n')
        self.assertEqual((self.cred / "codex-home/auth.json").read_text(), self.login)
        self.assertFalse((self.cred / "codex-home/moved-to").exists())

    def test_fallback_moves_the_login_records_moved_to_and_gives_it_back(self):
        home = self.cred / "codex-home"
        SIGNIN.credential("codex", str(self.trial), move_codex_login=True)
        self.assertEqual(self.files()["openai-codex/auth.json"], self.login)
        self.assertFalse((home / "auth.json").exists())
        self.assertEqual((home / "moved-to").read_text(), f"{self.trial}\n")
        other = Path(self.tmp, "other")
        other.mkdir()
        with self.assertRaisesRegex(RuntimeError, re.escape(str(self.trial))):  # one live copy, never two
            SIGNIN.credential("codex", str(other))
        with self.assertRaises(RuntimeError):
            SIGNIN.give_back(str(other))
        SIGNIN.give_back(str(self.trial))
        self.assertEqual((home / "auth.json").read_text(), self.login)
        self.assertNotIn("openai-codex/auth.json", self.files())

    def test_giving_back_never_replaces_a_login_already_in_the_store(self):
        SIGNIN.credential("codex", str(self.trial), move_codex_login=True)
        (self.cred / "codex-home/auth.json").write_text("signed in again")
        with self.assertRaises(RuntimeError):
            SIGNIN.give_back(str(self.trial))
        self.assertEqual((self.cred / "codex-home/auth.json").read_text(), "signed in again")

    def test_a_login_the_agent_made_a_link_is_not_given_back(self):
        SIGNIN.credential("codex", str(self.trial), move_codex_login=True)
        login = self.trial / "cred/openai-codex/auth.json"
        login.unlink()
        login.symlink_to(Path(self.tmp, "elsewhere"))
        with self.assertRaisesRegex(RuntimeError, "not a regular file"):
            SIGNIN.give_back(str(self.trial))
        self.assertFalse(os.path.lexists(self.cred / "codex-home/auth.json"))

    def test_a_token_that_ends_before_the_limit_plus_30_minutes_is_refused(self):
        now = time.time()
        for claims in ({"exp": now - 1}, {"exp": now + 269 * 60}, {}):
            self.codex_login(**claims)
            for moved in (False, True):
                with self.assertRaises(ValueError) as caught:
                    SIGNIN.credential("codex", str(self.trial), move_codex_login=moved)
                self.assert_no_token(str(caught.exception))
            self.assertFalse((self.trial / "cred").exists())
            self.assertTrue((self.cred / "codex-home/auth.json").exists())
        (self.cred / "claude-token").write_text(f"{CLAUDE}\n2026-01-01\n")
        with self.assertRaises(ValueError):
            SIGNIN.credential("claude", str(self.trial))
        self.codex_login(exp=now + 91 * 60)
        SIGNIN.credential("codex", str(self.trial), limit_min=60)

    def test_a_malformed_claude_token_file_is_refused_without_its_text(self):
        for text in ("", f"{CLAUDE}\n{REFRESH}\n", f'{{"refreshToken": "{REFRESH}"}}', f"{CLAUDE} {REFRESH}"):
            (self.cred / "claude-token").write_text(text)
            with self.assertRaises(ValueError) as caught:
                SIGNIN.credential("claude", str(self.trial))
            self.assert_no_token(str(caught.exception))

    def test_the_credential_folder_is_created_fresh(self):
        (self.trial / "cred").mkdir()
        for family in ("claude", "codex"):
            with self.assertRaises(FileExistsError):
                SIGNIN.credential(family, str(self.trial))
        self.assertEqual(self.files(), {})

    def test_claude_status_falls_back_to_the_settings_env_and_records_the_path(self):
        SIGNIN.credential("claude", str(self.trial))
        self.fake("sandbox-exec", 'shift 2\nexec "$@"\n')
        self.fake("claude", '[ -z "$CLAUDE_CODE_OAUTH_TOKEN" ] || exit 9\n'
                            f'if grep -q {CLAUDE} "$CLAUDE_CONFIG_DIR/settings.json" 2>/dev/null; then\n'
                            f"echo '{{\"loggedIn\": true, \"authMethod\": \"{CLAUDE}\", \"email\": \"a@b\"}}'\n"
                            "else echo '{\"loggedIn\": false}'; exit 1; fi\n")
        line = SIGNIN.checked(str(self.trial), SIGNIN.claude_status)
        self.assertEqual(line, {"ok": True, "authMethod": "<redacted>", "subscriptionType": None,
                                "path": "settings.json env"})

    def test_a_failed_claude_status_records_what_the_program_said(self):
        SIGNIN.credential("claude", str(self.trial))
        self.fake("sandbox-exec", f"echo 'claude: not found {CLAUDE}' >&2\nexit 71\n")
        line = SIGNIN.checked(str(self.trial), SIGNIN.claude_status)
        self.assertFalse(line["ok"])
        self.assertEqual(line["says"], "exit 71: claude: not found <redacted>")

    def test_codex_status_needs_a_chatgpt_login(self):
        SIGNIN.credential("codex", str(self.trial))
        self.fake("sandbox-exec", 'shift 2\nexec "$@"\n')
        for says, ok in ((f"Logged in using ChatGPT {self.access}", True), ("Not logged in", False)):
            self.fake("codex", f"[ -f \"$CODEX_HOME/auth.json\" ] && echo '{says}' >&2\n")
            line = SIGNIN.checked(str(self.trial), SIGNIN.codex_status)
            self.assertEqual((line["ok"], line["says"]), (ok, says.replace(self.access, "<redacted>")))

    def test_the_command_gives_the_moved_login_back_and_writes_no_token(self):
        self.fake("sandbox-exec", 'shift 2\nexec "$@"\n')
        self.fake("codex", f'grep -q {REFRESH} "$CODEX_HOME/auth.json" && echo "Logged in using ChatGPT {REFRESH}"\n')
        out = Path(self.tmp, "signin.json")
        for flags, code in ((["--move-codex-login"], 0), ([], 1)):
            root = Path(self.tmp, f"root-{code}")
            with mock.patch.object(SIGNIN.lk_stack, "ROOT", str(root)), \
                    mock.patch.object(SIGNIN.lk_stack, "make_trial", lambda trial: os.makedirs(f"{trial}/work")), \
                    mock.patch.object(SIGNIN, "codex_provider", lambda trial: {"ok": True}), \
                    mock.patch("sys.argv", ["lk_signin.py", "--family", "codex", "--out", str(out), *flags]):
                self.assertEqual(SIGNIN.main(), code)
            self.assertEqual((self.cred / "codex-home/auth.json").read_text(), self.login)
            self.assert_no_token(out.read_text() + self.out.getvalue())

    def test_the_fallback_model_list_alone_is_not_discovery(self):
        def models(ids):
            with mock.patch.object(SIGNIN.lk_reach, "engine", lambda *_: contextlib.nullcontext(47100)), \
                    mock.patch.object(SIGNIN.lk_reach, "wait", lambda *_: {"models": [{"id": i} for i in ids]}):
                return SIGNIN.claude_provider(str(self.trial))["ok"]
        self.assertFalse(models([]))
        self.assertFalse(models(SIGNIN.CLAUDE_FALLBACK))
        self.assertTrue(models([*SIGNIN.CLAUDE_FALLBACK, "claude-code/claude-new"]))

    def test_provider_stacks_hold_the_trial_credential_and_the_codex_source_is_local(self):
        stacks, source = [], "local"

        def engine(trial, containers):
            stacks.append(containers)
            return contextlib.nullcontext(47100)

        def wait(port, function, payload, done):
            return {"status": "authenticated", "source": source, "models": [{"id": "openai-codex/new"}]}

        with mock.patch.object(SIGNIN.lk_reach, "engine", engine), mock.patch.object(SIGNIN.lk_reach, "wait", wait):
            self.assertTrue(SIGNIN.claude_provider(str(self.trial))["ok"])
            self.assertTrue(SIGNIN.codex_provider(str(self.trial))["ok"])
            source = "managed"
            self.assertFalse(SIGNIN.codex_provider(str(self.trial))["ok"])

        # The versions are the ones the family's trial stack pins: the check must not pass on another release.
        pinned = {family: yaml.safe_load((Path(SIGNIN.__file__).parent / f"stacks/{family}-iii.yaml").read_text())[
            "containers"] for family in ("claude", "codex")}
        family = "claude"

        def package(name, **fields):
            return {"worker": f"package://{name}", "version": pinned[family][name]["version"], **fields}
        self.assertEqual(pinned["codex"]["provider-openai-codex"]["version"], "0.6.0")
        self.assertEqual(stacks[0], {
            "state": package("state"), "llm-router": package("llm-router"),
            "provider-claude-code": package(
                "provider-claude-code", start_after=["state", "llm-router"],
                environment={"CLAUDE_CONFIG_DIR": f"{self.trial}/cred/claude-code"},
                working_dir=f"{self.trial}/provider-claude-code")})
        self.assertEqual(Path(self.trial, "provider-claude-code/config.yaml").read_text(),
                         "harness: {enabled: false}\n")
        family = "codex"
        self.assertEqual(stacks[1], {
            "state": package("state"), "secrets": package("secrets"), "llm-router": package("llm-router"),
            "provider-openai-codex": package(
                "provider-openai-codex", start_after=["state", "secrets", "llm-router"],
                environment={"CODEX_HOME": f"{self.trial}/cred/openai-codex"})})

    def test_the_engine_stops_each_leftover_by_pid_and_reports_it(self):
        for down in (None, RuntimeError("pid 1 outlived iii kill")):
            with mock.patch.multiple(REACH.lk_stack, free_port=lambda: 47100,
                                     up=lambda *_: {"port": 47100, "pid": 1}, down=mock.Mock(side_effect=down),
                                     leftovers=lambda *_: [11, 12]), \
                    mock.patch.object(REACH.os, "kill", side_effect=[ProcessLookupError, None]) as kill:
                with self.assertRaisesRegex(RuntimeError, "pid 11, 12"):
                    with REACH.engine(str(self.trial), {}):
                        pass
            self.assertEqual(kill.mock_calls, [mock.call(11, signal.SIGTERM), mock.call(12, signal.SIGTERM)])

    def test_the_engine_runs_in_stack_beside_the_trial_home(self):
        # The secrets worker refuses a key file inside its project, and its key is under HOME.
        up = mock.Mock(return_value={"port": 47100, "pid": 1})
        with mock.patch.multiple(REACH.lk_stack, free_port=lambda: 47100, up=up, down=mock.Mock(),
                                 leftovers=lambda *_: []):
            with REACH.engine(str(self.trial), {"state": {}}):
                pass
        compose = Path(up.call_args.args[0])
        self.assertEqual(compose, Path(self.trial, "stack/worker-compose.yaml"))
        self.assertEqual(json.loads(compose.read_text())["containers"], {"state": {}})
        self.assertNotIn(compose.parent, Path(REACH.lk_stack.env_map(str(self.trial))["HOME"]).parents)

    def test_the_engine_refuses_beside_another_lookout_stack(self):
        with mock.patch.multiple(REACH.lk_stack, free_port=lambda: 47101, up=mock.DEFAULT) as fakes:
            with self.assertRaisesRegex(RuntimeError, "another Lookout stack"):
                with REACH.engine(str(self.trial), {}):
                    pass
        fakes["up"].assert_not_called()

    def test_names_of_a_skill_text(self):
        names = REACH.names("Go-ahead: go to `path://` containers. Trusty pythonic text. `npm i iii-sdk`")
        self.assertEqual([k for k, v in names.items() if v], ["path://"])
        self.assertEqual(list(names), ["python", "rust", "go", "path://", "iii.worker.yaml", "pip install iii-sdk",
                                       "cargo add iii-sdk", "go get github.com/iii-hq/iii/sdk/packages/go/iii"])
        self.assertTrue(all(REACH.names(
            "Python, Rust or Go, iii.worker.yaml, path://x, pip install iii-sdk, cargo add iii-sdk, "
            "go get github.com/iii-hq/iii/sdk/packages/go/iii@v1").values()))


if __name__ == "__main__":
    unittest.main()
