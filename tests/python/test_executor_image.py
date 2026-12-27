"""The executor: one image of tools, the checkout's scripts mounted into it.

`scripts/run_in_image.sh` is the host side every runner shares (GitHub's jobs
and the Console's Docker executions); `scripts/executor.sh` is what each
phase does inside the image.
"""

import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import tempfile
import textwrap
import time
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
TAG = "ghcr.io/iii-hq/harness-e2e:tools-" + hashlib.sha256((ROOT / "Dockerfile").read_bytes()).hexdigest()[:12]
DIGEST = "ghcr.io/iii-hq/harness-e2e@sha256:" + "d" * 64

# Logs each call, one argument per line and a blank line after it. `pull`
# succeeds when FAKE_PUBLISHED is set; `image inspect` finds the image once it
# was pulled or built, with a digest either way, as the containerd image store
# gives a local build one too. `build` fails with FAKE_BUILD_EXIT. `run`
# writes its --cidfile, prints FAKE_RUN_STDERR on stderr and exits with
# FAKE_RUN_EXIT; FAKE_RUN_EXIT=125 is a container that never started (no
# cid), and FAKE_RUN_BLOCKS keeps it running until `docker stop` names its cid.
FAKE_DOCKER = textwrap.dedent("""\
    #!/usr/bin/env bash
    printf '%s\\n' "$@" '' >>"$FAKE_LOG"
    case "$1 ${2:-}" in
      "pull "*) [[ -n "${FAKE_PUBLISHED:-}" ]] && touch "$FAKE_STATE/present" ;;
      "build "*) cat >/dev/null; [[ -z "${FAKE_BUILD_EXIT:-}" ]] || exit "$FAKE_BUILD_EXIT"; touch "$FAKE_STATE/present" ;;
      "image inspect") [[ -f "$FAKE_STATE/present" ]] && printf '%s\\n' "$FAKE_DIGEST" ;;
      "run "*)
        [[ "${FAKE_RUN_EXIT:-0}" != 125 ]] || exit 125
        while [[ "$1" != --cidfile ]]; do shift; done
        printf 'cid-4f2a' >"$2"
        [[ -z "${FAKE_RUN_STDERR:-}" ]] || printf '%s\\n' "$FAKE_RUN_STDERR" >&2
        if [[ -n "${FAKE_RUN_BLOCKS:-}" ]]; then
          printf '%s' "$$" >"$FAKE_STATE/run.pid"
          exec sleep 30
        fi
        exit "${FAKE_RUN_EXIT:-0}"
        ;;
      "stop "*) [[ "${!#}" == cid-4f2a ]] && kill "$(<"$FAKE_STATE/run.pid")" ;;
    esac
""")


def calls(log: Path) -> list[list[str]]:
    return [block.split("\n") for block in log.read_text().split("\n\n") if block]


def pairs(call: list[str]) -> set[tuple[str, str]]:
    return {(call[i], call[i + 1]) for i in range(len(call) - 1)}


class WrapperTests(unittest.TestCase):
    def setUp(self):
        self.directory = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.directory)
        self.root = self.directory / "checkout"
        (self.root / "scripts").mkdir(parents=True)
        shutil.copy(ROOT / "scripts/run_in_image.sh", self.root / "scripts")
        shutil.copy(ROOT / "Dockerfile", self.root)
        (self.directory / "bin").mkdir()
        docker = self.directory / "bin/docker"
        docker.write_text(FAKE_DOCKER)
        docker.chmod(0o755)
        (self.directory / "state").mkdir()
        (self.directory / "tmp").mkdir()
        self.log = self.directory / "docker.log"
        self.artifacts = self.root / "target/harness-e2e-exact-stack"

    def environment(self, published=True, env=None):
        return {
            "PATH": f"{self.directory / 'bin'}:{os.environ['PATH']}", "HOME": str(self.directory),
            "FAKE_LOG": str(self.log), "FAKE_STATE": str(self.directory / "state"),
            "FAKE_DIGEST": DIGEST, "TMPDIR": str(self.directory / "tmp"),
            **({"FAKE_PUBLISHED": "1"} if published else {}), **(env or {}),
        }

    def run_wrapper(self, *args, published=True, env=None, status=0):
        result = subprocess.run(["bash", str(self.root / "scripts/run_in_image.sh"), *args],
                                env=self.environment(published, env), capture_output=True, text=True)
        self.assertEqual(result.returncode, status, result.stderr)
        return result, calls(self.log) if self.log.exists() else []

    def checkout_tree(self):
        """What a real checkout holds besides scripts/: the evaluator's source and fixtures among it."""
        for directory in ("config", "stacks", "schemas", "docs", "src/scenarios/kanban",
                          "tests/fixtures/chess-worker", "tests/fixtures/visual-worker",
                          "tests/fixtures/alertmanager-route-match", "fixtures/release_train_recovery",
                          "fixtures/cross_repo_contract_migration"):
            (self.root / directory).mkdir(parents=True, exist_ok=True)
        (self.root / "src/scenarios/kanban/catalog.json").write_text("{}")
        (self.root / "src/scenarios/alertmanager_route_match.rs").write_text("")
        (self.root / "tests/fixtures/alertmanager-route-match/oracle.json").write_text("{}")
        # What an execution that runs every group from one checkout leaves
        # below target/ by the time a later group starts.
        for directory in ("harness-e2e-contract/workers/runner/bin", "execution-template", "kanban-fixture",
                          "registry-sources/registry", "registry-sources/e2e-fixture",
                          "registry-verification-fixture", "trending-topics-fixture", "harness-e2e-campaign",
                          "artifacts/e2e-observation-1-campaign-case-other-gh-1"):
            (self.root / "target" / directory).mkdir(parents=True)
        (self.root / "target/harness-e2e-contract/workers/runner/bin/harness-e2e").write_text("")

    def group_volumes(self, group):
        if self.log.exists():
            self.log.unlink()
        _, invoked = self.run_wrapper("group", env={
            "HARNESS_E2E_CAMPAIGN_GROUP_ID": group,
            "HARNESS_E2E_ARTIFACTS_DIR": str(self.root.resolve() / "target/artifacts/own")})
        run = next(call for call in invoked if call[0] == "run")
        # Over a target/ of the group's own, never the checkout's.
        self.assertIn(("--mount", f'type=tmpfs,"dst={self.root.resolve()}/target",tmpfs-size=67108864'), pairs(run))
        return sorted(value for flag, value in pairs(run) if flag == "--volume")

    def test_a_group_sees_the_fixtures_its_own_case_reads_and_no_others(self):
        self.checkout_tree()
        root = self.root.resolve()
        base = [f"{root}/{path}:{root}/{path}:ro" for path in (
            "scripts", "config", "stacks", "schemas", "target/harness-e2e-contract", "target/execution-template")]
        base.append(f"{root}/target/artifacts/own:{root}/target/artifacts/own")
        # What a released runner or the launcher reads from disk for that
        # case alone; src/, the rest of tests/ and docs/ are never there, nor
        # another group's evidence, the campaign's summary or another case's
        # fixture below target/. Only the artifacts and the Kanban checkout,
        # where the bootstrap installs, are writable.
        for group, extra in [
            ("case-alertmanager-route-match", []),
            ("case-kanban-c1-foundation", ["src/scenarios/kanban/catalog.json:ro", "target/kanban-fixture"]),
            ("case-chess-engine-build", ["tests/fixtures/chess-worker:ro"]),
            ("case-form-flow-build", ["tests/fixtures/visual-worker:ro"]),
            ("case-state-machine-canvas-build", ["tests/fixtures/visual-worker:ro"]),
            ("case-release-train-recovery", ["fixtures/release_train_recovery:ro"]),
            ("case-cross-repo-contract-migration", ["fixtures/cross_repo_contract_migration:ro"]),
            ("case-registry-implementation", ["target/registry-sources/registry:ro",
                                              "target/registry-sources/e2e-fixture:ro"]),
            ("case-registry-verification", ["target/registry-sources/registry:ro",
                                            "target/registry-verification-fixture:ro"]),
            ("case-trending-topics-build", ["target/trending-topics-fixture:ro"]),
        ]:
            with self.subTest(group=group):
                expected = base + [f"{root}/{path.removesuffix(':ro')}:{root}/{path}" for path in extra]
                self.assertEqual(self.group_volumes(group), sorted(expected))
        # The workers a commit built run again after an artifact dropped the bit.
        self.assertTrue(os.access(root / "target/harness-e2e-contract/workers/runner/bin/harness-e2e", os.X_OK))
        # A path the checkout lacks (the Console writes only what the
        # scripts read) is not mounted.
        shutil.rmtree(self.root / "tests/fixtures/chess-worker")
        shutil.rmtree(self.root / "schemas")
        shutil.rmtree(self.root / "target/execution-template")
        self.assertEqual(self.group_volumes("case-chess-engine-build"), sorted(base[:3] + [base[4], base[6]]))
        # Neither is a link a build left below target/: the host would follow
        # it out of the checkout, to bind what it names or to chmod it.
        outside = self.directory / "host-file"
        outside.write_text("")
        shutil.rmtree(self.root / "target/trending-topics-fixture")
        (self.root / "target/trending-topics-fixture").symlink_to(self.directory)
        (self.root / "target/harness-e2e-contract/workers/runner/bin/linked").symlink_to(outside)
        self.assertEqual(self.group_volumes("case-trending-topics-build"), sorted(base[:3] + [base[4], base[6]]))
        self.assertFalse(os.access(outside, os.X_OK))
        # Nor is a directory reached through one: the registry's sources and
        # the contract's workers, moved out of the checkout behind a link.
        for linked in ("registry-sources", "harness-e2e-contract"):
            shutil.move(self.root / "target" / linked, self.directory / linked)
            (self.root / "target" / linked).symlink_to(self.directory / linked)
        hidden = self.directory / "harness-e2e-contract/workers/runner/bin/harness-e2e"
        hidden.chmod(0o644)
        self.assertEqual(self.group_volumes("case-registry-implementation"), sorted(base[:3] + [base[6]]))
        self.assertFalse(os.access(hidden, os.X_OK))

    def test_a_group_starts_only_on_an_artifacts_directory_of_its_own_below_target(self):
        """The launcher refuses any other; unbound, its evidence would go with the container."""
        root = self.root.resolve()
        (root / "target/inside").mkdir(parents=True)
        (root / "target/out").symlink_to(self.directory)
        (root / "target/in").symlink_to(root / "target/inside")
        for path in (self.directory / "elsewhere", root / "target", f"{root}/target/", f"{root}/target/../elsewhere",
                     f"{root}/target/new/../../elsewhere", root / "target/out", root / "target/out/sub",
                     root / "target/in", root / "target/in/sub"):
            with self.subTest(path=path):
                result, invoked = self.run_wrapper("group", env={"HARNESS_E2E_ARTIFACTS_DIR": str(path)}, status=2)
                self.assertIn("is not a directory of its own below", result.stderr)
                self.assertFalse(any(call[0] == "run" for call in invoked))
        for made in (self.directory / "elsewhere", root / "elsewhere", self.directory / "sub",
                     root / "target/inside/sub", root / "target/new"):
            self.assertFalse(made.exists(), made)
        # Two dots in a name lead nowhere.
        _, invoked = self.run_wrapper("group", env={"HARNESS_E2E_ARTIFACTS_DIR": f"{root}/target/a..b/"})
        run = next(call for call in invoked if call[0] == "run")
        self.assertIn(("--volume", f"{root}/target/a..b:{root}/target/a..b"), pairs(run))

    def test_a_group_runs_in_the_published_image_with_the_checkout_mounted_where_it_is(self):
        root = self.root.resolve()
        result, invoked = self.run_wrapper("group", env={
            "HARNESS_E2E_CONTRACT": "target/contract.json", "HARNESS_E2E_CAMPAIGN_GROUP_ID": "case-minimal-path",
            "DEEPSEEK_API_KEY": "secret-value", "EXECUTION_KEY": "42", "CI": "true", "GITHUB_TOKEN": "ghs_token",
            "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "url.x.insteadOf", "GIT_CONFIG_VALUE_0": "y",
            "GIT_CONFIG_GLOBAL": "/host/gitconfig", "UNRELATED": "1", "HARNESS_E2E_EXECUTOR_IMAGE": "stale",
            "HARNESS_E2E_EXECUTOR_USER": "0:0", "HARNESS_E2E_REGISTRY_MIRRORS": "mcr.microsoft.com=http://172.17.0.1:5001",
        })
        self.assertEqual(invoked[0], ["pull", "--quiet", TAG])
        run = next(call for call in invoked if call[0] == "run")
        self.assertEqual(run[-4:], [TAG, "bash", "scripts/executor.sh", "group"])
        options = pairs(run[:-4])
        cidfile = run[run.index("--cidfile") + 1]
        self.assertTrue(cidfile.startswith(f"{self.directory / 'tmp'}/harness-e2e-executor."))
        self.assertFalse(Path(cidfile).exists(), "the container id file is removed afterwards")
        # Its own Docker daemon, started as root in a privileged container
        # with a labelled volume for its data, and the group run as the
        # caller: never the host's socket or network.
        self.assertIn("--privileged", run)
        for pair in [
            ("--user", "0:0"),
            ("--cgroupns", "private"),
            ("--env", f"HARNESS_E2E_EXECUTOR_USER={os.getuid()}:{os.getgid()}"),
            ("--mount", "type=volume,dst=/var/lib/docker,volume-label=harness-e2e.execution=42,"
                        "volume-label=harness-e2e.phase=group,volume-label=harness-e2e.group=case-minimal-path"),
            ("--security-opt", "no-new-privileges"),
            # The scripts read-only, its artifacts alone writable: the
            # group's subject cannot rewrite the scripts the host runs after
            # it, and sees no more of the checkout than the group reads.
            ("--volume", f"{root}/scripts:{root}/scripts:ro"),
            ("--mount", f'type=tmpfs,"dst={root}/target",tmpfs-size=67108864'),
            ("--volume", f"{root}/target/harness-e2e-shadow:{root}/target/harness-e2e-shadow"),
            ("--workdir", str(root)),
            ("--env", f"HARNESS_E2E_EXECUTOR_IMAGE={DIGEST}"),
            ("--label", "harness-e2e.execution=42"),
            ("--label", "harness-e2e.phase=group"),
            ("--label", "harness-e2e.group=case-minimal-path"),
        ]:
            self.assertIn(pair, options)
        self.assertEqual(sorted(value for flag, value in options if flag == "--volume"),
                         [f"{root}/scripts:{root}/scripts:ro",
                          f"{root}/target/harness-e2e-shadow:{root}/target/harness-e2e-shadow"])
        for flag in ("--group-add", "--network", "--env-file"):
            self.assertNotIn(flag, run)
        self.assertFalse(any("docker.sock" in value or value.startswith("TMPDIR=") for value in run))
        passed = sorted(value for flag, value in options if flag == "--env" and "=" not in value)
        # By name only: the values never reach the command line. The subject
        # has a shell in a group, so no GitHub token enters it.
        self.assertEqual(passed, ["CI", "DEEPSEEK_API_KEY", "EXECUTION_KEY", "GIT_CONFIG_COUNT", "GIT_CONFIG_KEY_0",
                                  "GIT_CONFIG_VALUE_0", "HARNESS_E2E_CAMPAIGN_GROUP_ID", "HARNESS_E2E_CONTRACT",
                                  "HARNESS_E2E_REGISTRY_MIRRORS"])
        self.assertNotIn("secret-value", "\n".join(run))
        self.assertNotIn("not published", result.stderr)

    def test_the_lookout_group_alone_has_no_privilege_and_no_docker_daemon(self):
        """The host keeps that test's answer key: its agent must not reach the host. Root starts it as it
        starts every group, so the credentials in the container's environment are not its user's to read."""
        root = self.root.resolve()
        result_dir = f"{root}/target/lookout-result"
        mounted = ("--volume", f"{result_dir}:{result_dir}:ro")
        for group, unprivileged in (("case-lookout-build", True), ("case-minimal-path", False), ("", False)):
            for exists in (False, True):
                with self.subTest(group=group, exists=exists):
                    shutil.rmtree(result_dir, ignore_errors=True)
                    if exists:
                        os.makedirs(result_dir)
                    self.log.unlink(missing_ok=True)
                    _, invoked = self.run_wrapper("group", env={
                        "HARNESS_E2E_CAMPAIGN_GROUP_ID": group, "HARNESS_E2E_LOOKOUT_RESULT_DIR": result_dir,
                        "HARNESS_E2E_EXECUTOR_USER": "0:0"})
                    run = next(call for call in invoked if call[0] == "run")
                    options = pairs(run)
                    self.assertEqual(mounted in options, unprivileged and exists)
                    self.assertIn(("--env", "HARNESS_E2E_LOOKOUT_RESULT_DIR"), options)
                    self.assertIn(("--security-opt", "no-new-privileges"), options)
                    self.assertEqual([value for flag, value in zip(run, run[1:]) if flag == "--user"], ["0:0"])
                    self.assertIn(("--env", f"HARNESS_E2E_EXECUTOR_USER={os.getuid()}:{os.getgid()}"), options)
                    for flag in ("--privileged", "--cgroupns"):
                        self.assertEqual(flag in run, not unprivileged, flag)
                    self.assertEqual(any("/var/lib/docker" in value for value in run), not unprivileged)
                    self.assertFalse(any(value.startswith(("--cap-add", "--device", "--pid")) for value in run))
                    self.assertFalse(any("docker.sock" in value for value in run))

    def test_the_env_files_names_tell_the_phase_which_variables_are_credentials(self):
        credentials = self.directory / "provider-credentials.env"
        credentials.write_text("# the Console's\nOPENAI_API_KEY=sk-openai-secret\n  ZAI_API_KEY=sk-zai-secret\n"
                               "lower=x\nNOT A NAME=x\n\nANTHROPIC_API_KEY=sk-anthropic-secret")
        _, invoked = self.run_wrapper("--env-file", str(credentials), "group",
                                      env={"HARNESS_E2E_CREDENTIALS": "GITHUB_TOKEN PATH"})
        run = next(call for call in invoked if call[0] == "run")
        options = pairs(run)
        self.assertIn(("--env-file", str(credentials)), options)
        self.assertEqual([value for flag, value in options if value.startswith("HARNESS_E2E_CREDENTIALS")],
                         ["HARNESS_E2E_CREDENTIALS=OPENAI_API_KEY ZAI_API_KEY ANTHROPIC_API_KEY"])
        self.assertNotIn("secret", "\n".join(run))
        # Without a file, no phase is told of any.
        self.log.unlink()
        _, invoked = self.run_wrapper("group", env={"HARNESS_E2E_CREDENTIALS": "GITHUB_TOKEN"})
        run = next(call for call in invoked if call[0] == "run")
        self.assertFalse(any("HARNESS_E2E_CREDENTIALS" in value for value in run))

    def test_a_subscription_logins_access_token_comes_by_file_and_the_rest_by_name_to_a_group_alone(self):
        credentials = self.directory / "provider-credentials.env"
        credentials.write_text("CODEX_ACCESS_TOKEN=eyJ-token-secret\n")
        metadata = {"CODEX_ACCOUNT_ID": "acct-1", "CLAUDE_CODE_EXPIRES_AT": "1900000000000"}
        for phase in (["group"], ["prepare", "build"], ["prepare", "assemble"], ["finalize"]):
            with self.subTest(phase=phase):
                if self.log.exists():
                    self.log.unlink()
                _, invoked = self.run_wrapper("--env-file", str(credentials), *phase, env=metadata)
                run = next(call for call in invoked if call[0] == "run")
                self.assertNotIn("secret", "\n".join(run))
                for name in metadata:
                    self.assertEqual(("--env", name) in pairs(run), phase == ["group"], name)
                if phase == ["group"]:
                    self.assertIn(("--env", "HARNESS_E2E_CREDENTIALS=CODEX_ACCESS_TOKEN"), pairs(run))

    def test_only_resolving_and_fixtures_get_the_github_token_and_only_a_group_privileges(self):
        root = self.root.resolve()
        for phase in (["prepare", "resolve"], ["prepare", "fixtures"], ["prepare", "build"],
                      ["prepare", "materialize"], ["prepare", "assemble"], ["finalize"]):
            with self.subTest(phase=phase):
                if self.log.exists():
                    self.log.unlink()
                _, invoked = self.run_wrapper(*phase, env={"GITHUB_TOKEN": "ghs_token"})
                run = next(call for call in invoked if call[0] == "run")
                self.assertEqual(("--env", "GITHUB_TOKEN") in pairs(run), phase[1:] in (["resolve"], ["fixtures"]))
                # Only target/ is writable: a pinned commit's build, the
                # stack's runner or the finalizer cannot rewrite the scripts.
                volumes = [value for flag, value in zip(run, run[1:]) if flag == "--volume"]
                self.assertEqual(volumes, [f"{root}:{root}:ro", f"{root}/target:{root}/target"])
                self.assertIn(("--user", f"{os.getuid()}:{os.getgid()}"), pairs(run))
                self.assertIn(("--security-opt", "no-new-privileges"), pairs(run))
                for flag in ("--privileged", "--cgroupns", "--mount", "--group-add", "--network"):
                    self.assertNotIn(flag, run)
                self.assertFalse(any("docker.sock" in value or "EXECUTOR_USER" in value for value in run))

    def test_only_resolving_gets_the_fixture_token(self):
        for phase in (["prepare", "resolve"], ["prepare", "fixtures"], ["prepare", "build"],
                      ["prepare", "materialize"], ["prepare", "assemble"], ["group"], ["finalize"]):
            with self.subTest(phase=phase):
                if self.log.exists():
                    self.log.unlink()
                _, invoked = self.run_wrapper(*phase, env={"FIXTURE_TOKEN": "ghs_fixture"})
                run = next(call for call in invoked if call[0] == "run")
                self.assertEqual(("--env", "FIXTURE_TOKEN") in pairs(run), phase == ["prepare", "resolve"])
                self.assertFalse(any("ghs_fixture" in value for value in run))

    def test_the_build_alone_mounts_the_build_cache_where_it_is(self):
        cache = self.directory / "data/worker-builds"
        for phase, mounted in ((["prepare", "build"], True), (["prepare", "materialize"], False), (["group"], False)):
            with self.subTest(phase=phase[0]):
                if self.log.exists():
                    self.log.unlink()
                _, invoked = self.run_wrapper(*phase, env={"HARNESS_E2E_WORKER_BUILDS": str(cache)})
                run = next(call for call in invoked if call[0] == "run")
                self.assertEqual(("--volume", f"{cache}:{cache}") in pairs(run), mounted)
                self.assertIn(("--env", "HARNESS_E2E_WORKER_BUILDS"), pairs(run))
        self.assertTrue(cache.is_dir())

    def test_the_build_gets_no_credentials_by_name_or_file(self):
        credentials = self.directory / "provider-credentials.env"
        credentials.write_text("OPENAI_API_KEY=sk-openai-secret\n")
        result, invoked = self.run_wrapper("--env-file", str(credentials), "prepare", "build",
                                           env={"DEEPSEEK_API_KEY": "sk-deepseek", "GITHUB_TOKEN": "ghs_token"})
        run = next(call for call in invoked if call[0] == "run")
        for flag, value in (("--env-file", str(credentials)), ("--env", "DEEPSEEK_API_KEY"),
                            ("--env", "GITHUB_TOKEN")):
            self.assertNotIn((flag, value), pairs(run))
        self.assertFalse(any(value.startswith("HARNESS_E2E_CREDENTIALS") for value in run))
        self.assertIn("prepare build takes no credentials", result.stderr)
        self.log.unlink()
        _, invoked = self.run_wrapper("prepare", "assemble", env={"DEEPSEEK_API_KEY": "sk-deepseek"})
        self.assertIn(("--env", "DEEPSEEK_API_KEY"), pairs(next(call for call in invoked if call[0] == "run")))

    def test_prepare_without_a_step_runs_each_in_a_container_of_its_own(self):
        _, invoked = self.run_wrapper("--env-file", "/secrets/providers.env", "prepare",
                                      env={"GITHUB_TOKEN": "ghs_token"})
        runs = [call for call in invoked if call[0] == "run"]
        self.assertEqual([run[run.index("scripts/executor.sh") + 1:] for run in runs],
                         [["prepare", "resolve"], ["prepare", "build"], ["prepare", "materialize"],
                          ["prepare", "assemble"]])
        # The token where it resolves, the credentials where they assemble:
        # neither where the commits a stack pins are built.
        self.assertEqual([("--env", "GITHUB_TOKEN") in pairs(run) for run in runs], [True, False, False, False])
        self.assertEqual([("--env-file", "/secrets/providers.env") in pairs(run) for run in runs],
                         [False, False, False, True])

    def test_an_unpublished_image_is_built_here_and_said_out_loud(self):
        result, invoked = self.run_wrapper("--env-file", "/secrets/providers.env", "prepare", "assemble",
                                           published=False)
        self.assertEqual([call[:2] for call in invoked[:3]],
                         [["pull", "--quiet"], ["image", "inspect"], ["build", "--tag"]])
        self.assertIn(f"::warning::{TAG} is not published; building it from {self.root.resolve()}/Dockerfile",
                      result.stderr)
        run = next(call for call in invoked if call[0] == "run")
        # Built here, it has no registry digest: the execution records the tag.
        self.assertIn(f"HARNESS_E2E_EXECUTOR_IMAGE={TAG}", run)
        self.assertEqual(run[run.index("--env-file") + 1], "/secrets/providers.env")
        self.assertEqual(run[-5:], [TAG, "bash", "scripts/executor.sh", "prepare", "assemble"])

    def test_an_image_that_cannot_be_had_fails_the_group_as_infrastructure(self):
        _, invoked = self.run_wrapper("group", published=False, status=7, env={
            "FAKE_BUILD_EXIT": "7", "HARNESS_E2E_ARTIFACTS_DIR": str(self.artifacts)})
        self.assertFalse(any(call[0] == "run" for call in invoked))
        failure = json.loads((self.artifacts / "failure.json").read_text())
        self.assertEqual(failure, {"phase": "executor_image", "outcome": "infra_failed",
                                   "error": f"could not pull or build {TAG}", "exit_code": 7})

    def test_a_container_that_never_started_fails_the_group_as_infrastructure(self):
        self.run_wrapper("group", status=125, env={
            "FAKE_RUN_EXIT": "125", "HARNESS_E2E_ARTIFACTS_DIR": str(self.artifacts)})
        failure = json.loads((self.artifacts / "failure.json").read_text())
        self.assertEqual((failure["phase"], failure["outcome"], failure["exit_code"]),
                         ("executor_start", "infra_failed", 125))

    def test_a_phase_that_fails_in_its_container_fails_the_wrapper_and_keeps_its_own_account(self):
        self.artifacts.mkdir(parents=True)
        (self.artifacts / "failure.json").write_text('{"phase":"execution"}')
        self.run_wrapper("group", status=3, env={
            "FAKE_RUN_EXIT": "3", "HARNESS_E2E_ARTIFACTS_DIR": str(self.artifacts)})
        self.assertEqual(json.loads((self.artifacts / "failure.json").read_text()), {"phase": "execution"})
        # A phase with no artifact directory writes none.
        self.run_wrapper("finalize", status=3, env={"FAKE_RUN_EXIT": "3"})

    def test_a_group_that_fails_before_its_launcher_recorded_anything_says_so(self):
        # Its Docker daemon did not start, say: the container ran and exited
        # 1 with no failure.json.
        self.run_wrapper("group", status=1, env={
            "FAKE_RUN_EXIT": "1", "HARNESS_E2E_ARTIFACTS_DIR": str(self.artifacts)})
        self.assertEqual(json.loads((self.artifacts / "failure.json").read_text()), {
            "phase": "executor", "outcome": "infra_failed", "exit_code": 1,
            "error": "the group's executor container exited 1 before the group recorded a failure"})
        # Only a group's: the fixtures a group job checks out first are not
        # the group's failure.
        (self.artifacts / "failure.json").unlink()
        self.run_wrapper("prepare", "fixtures", status=1, env={
            "FAKE_RUN_EXIT": "1", "HARNESS_E2E_ARTIFACTS_DIR": str(self.artifacts)})
        self.assertFalse((self.artifacts / "failure.json").exists())

    def test_a_preparation_step_keeps_what_it_printed_and_one_that_fails_names_itself(self):
        prepared = self.root / "target/harness-e2e-prepare"
        error = "error[PACKAGE_DOWNLOAD_FAILED]: container 'harness-e2e': could not download"
        result, _ = self.run_wrapper("prepare", "materialize", status=1,
                                     env={"FAKE_RUN_EXIT": "1", "FAKE_RUN_STDERR": error})
        # Still on the step's own stderr, and kept for the workflow to read.
        self.assertIn(error, result.stderr)
        self.assertIn(error, (prepared / "materialize.log").read_text())
        self.assertEqual((prepared / "failed").read_text(), "materialize\n")
        # The next step that runs starts over: it failed or it did not.
        self.run_wrapper("prepare", "assemble", env={"FAKE_RUN_STDERR": "[05:41:46] Downloading exact iii CLI"})
        self.assertFalse((prepared / "failed").exists())
        self.assertIn("Downloading exact iii CLI", (prepared / "assemble.log").read_text())
        # An image that cannot be had fails the step all the same.
        (self.directory / "state/present").unlink()
        self.run_wrapper("prepare", "resolve", published=False, status=7, env={"FAKE_BUILD_EXIT": "7"})
        self.assertEqual((prepared / "failed").read_text(), "resolve\n")
        # Only preparation keeps them.
        shutil.rmtree(prepared)
        self.run_wrapper("group", status=1, env={"FAKE_RUN_EXIT": "1", "FAKE_RUN_STDERR": error})
        self.assertFalse(prepared.exists())

    def test_an_interrupted_wrapper_stops_its_container(self):
        wrapper = subprocess.Popen(["bash", str(self.root / "scripts/run_in_image.sh"), "group"],
                                   env=self.environment(env={"FAKE_RUN_BLOCKS": "1"}),
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        started = self.directory / "state/run.pid"
        deadline = time.monotonic() + 10
        while not started.exists() and time.monotonic() < deadline:
            time.sleep(0.05)
        self.assertTrue(started.exists(), wrapper.stderr.read() if wrapper.poll() is not None else "not started")
        wrapper.send_signal(signal.SIGTERM)
        self.assertEqual(wrapper.wait(timeout=10), 143)
        wrapper.stdout.close()
        wrapper.stderr.close()
        self.assertIn(["stop", "--time", "30", "cid-4f2a"], calls(self.log))

    def test_the_image_is_named_by_the_dockerfile(self):
        result, invoked = self.run_wrapper("image")
        self.assertEqual(result.stdout, TAG + "\n")
        self.assertEqual(invoked, [])

    def test_the_image_turns_iii_telemetry_off(self):
        self.assertIn("ENV III_TELEMETRY_ENABLED=false", (ROOT / "Dockerfile").read_text().splitlines())


# Stand-ins for what the phases call, logging each call to $FAKE_LOG.
FAKE_SCRIPTS = {
    "prepare_execution.py": """\
        import json, os, pathlib, sys
        open(os.environ["FAKE_LOG"], "a").write("prepare " + " ".join(sys.argv[1:]) + "\\n")
        command = sys.argv[1]
        contract_dir = pathlib.Path("target/harness-e2e-contract")
        if command == "dispatch":
            contract_dir.mkdir(parents=True, exist_ok=True)
            (contract_dir / "execution.json").write_text(json.dumps({"suite": os.environ["DISPATCH_SUITE"]}))
        elif command == "runner":
            print(os.environ["FAKE_RUNNER"])
        elif command == "contracts":
            (contract_dir / "contracts").mkdir(parents=True, exist_ok=True)
            (contract_dir / "contracts/pr-r01.json").write_text("{}")
            (contract_dir / "contracts/resolution.json").write_text(json.dumps({
                "campaign_ids": ["pr-r01"], "matrix": {"include": [{"group_id": "case-minimal-path"}]}}))
        elif command == "runner-binary":
            print(os.environ["FAKE_RUNNER"])
    """,
    "exact_stack_campaign.py": """\
        import os, sys
        open(os.environ["FAKE_LOG"], "a").write("campaign " + " ".join(sys.argv[1:]) + "\\n")
        if sys.argv[1] == "manifest":
            open(sys.argv[sys.argv.index("--output") + 1], "w").write("{}")
    """,
    "run_e2e_campaign.py": """\
        import json, os, sys
        open(os.environ["FAKE_LOG"], "a").write("aggregate " + " ".join(sys.argv[1:]) + "\\n")
        summary = sys.argv[sys.argv.index("--summary") + 1]
        open(summary, "w").write(json.dumps({"campaign": os.path.basename(os.path.dirname(os.path.normpath(summary)))}))
    """,
    "run_exact_stack_group.sh": """\
        echo "group $HARNESS_E2E_CONTRACT $HARNESS_E2E_CAMPAIGN_GROUP_ID ${HARNESS_E2E_ASSEMBLE_ONLY:-} $HARNESS_E2E_ARTIFACTS_DIR" >>"$FAKE_LOG"
        [[ "$HARNESS_E2E_ARTIFACTS_DIR" != */attempt-1 ]]
    """,
}


class ExecutorTests(unittest.TestCase):
    def setUp(self):
        self.directory = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.directory)
        self.root = self.directory / "checkout"
        (self.root / "scripts").mkdir(parents=True)
        shutil.copy(ROOT / "scripts/executor.sh", self.root / "scripts")
        for name, body in FAKE_SCRIPTS.items():
            (self.root / "scripts" / name).write_text(textwrap.dedent(body))
        self.runner = self.directory / "harness-e2e"
        self.runner.write_text('#!/usr/bin/env bash\necho "runner $*" >>"$FAKE_LOG"\n'
                               'echo \'{"campaigns":[{"campaign_id":"pr-r01"}]}\'\n')
        self.runner.chmod(0o755)
        self.log = self.directory / "log"
        self.log.touch()

    def executor(self, *args, env=None):
        environment = {**os.environ, "FAKE_LOG": str(self.log), "FAKE_RUNNER": str(self.runner),
                       "EXECUTION_KEY": "42", "DISPATCH_SUITE": "pr", "TMPDIR": str(self.directory), **(env or {})}
        environment.pop("GIT_CONFIG_COUNT", None)
        # Run from elsewhere: the phases work from the checkout's root.
        return subprocess.run(["bash", str(self.root / "scripts/executor.sh"), *args], cwd=self.directory,
                              env=environment, capture_output=True, text=True)

    def test_preparation_materializes_with_the_stacks_runner_then_assembles_with_one_more_try(self):
        for step in ("resolve", "build", "materialize", "assemble"):
            result = self.executor("prepare", step)
            self.assertEqual(result.returncode, 0, result.stderr)
        # The steps run one by one: never all in one process.
        self.assertEqual(self.executor("prepare").returncode, 2)
        contract_dir = "--contract-dir target/harness-e2e-contract"
        assembly = f"{self.root}/target/harness-e2e-assembly"
        self.assertEqual([line.split(" --work-dir")[0] for line in self.log.read_text().splitlines()], [
            f"prepare dispatch {contract_dir}",
            f"prepare runtime {contract_dir}",
            f"prepare commits {contract_dir} --cache-dir target/worker-builds",
            f"prepare runner {contract_dir}",
            "runner test-plan materialize --profile pr",
            # Cut down to the slots the dispatch re-runs, when it names some.
            f"prepare slots {contract_dir}",
            f"prepare contracts {contract_dir} --execution-key 42 --oidc-audience release-control-harness-e2e",
            f"group target/harness-e2e-contract/contracts/pr-r01.json case-minimal-path 1 {assembly}/attempt-1",
            f"group target/harness-e2e-contract/contracts/pr-r01.json case-minimal-path 1 {assembly}/attempt-2",
            f"prepare lock {contract_dir} --assembled {assembly}/attempt-2/stack",
            "campaign validate --contract target/harness-e2e-contract/contracts/pr-r01.json",
        ])
        self.assertIn("::warning::stack assembly attempt 1 failed", result.stdout)
        suite = (self.root / "target/harness-e2e-contract/suite.json").read_text()
        self.assertEqual((self.root / "target/harness-e2e-contract/profile.json").read_text(), suite)

    def test_every_phase_forces_iii_telemetry_off_over_an_env_file(self):
        # --env-file (a provider_env_file) overrides the image's ENV.
        self.runner.write_text('#!/usr/bin/env bash\necho "telemetry=$III_TELEMETRY_ENABLED" >>"$FAKE_LOG"\n'
                               'echo \'{"campaigns":[{"campaign_id":"pr-r01"}]}\'\n')
        for step in ("resolve", "materialize"):
            result = self.executor("prepare", step, env={"III_TELEMETRY_ENABLED": "true"})
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("telemetry=false", self.log.read_text().splitlines())

    def test_finalize_aggregates_every_campaign_into_one_summary(self):
        # Nothing to aggregate is a failed finalizer, not an empty summary.
        self.assertNotEqual(self.executor("finalize", "aggregate").returncode, 0)
        for campaign in ("pr-r01", "smoke-r01"):
            (self.root / "target/harness-e2e-campaign" / campaign / "groups").mkdir(parents=True)
        result = self.executor("finalize", "aggregate")
        self.assertEqual(result.returncode, 0, result.stderr)
        aggregated = [line for line in self.log.read_text().splitlines() if line.startswith("aggregate")]
        self.assertEqual(len(aggregated), 2)
        self.assertIn(f"--e2e-bin {self.runner}", aggregated[0])
        self.assertIn("--execution-id 42", aggregated[0])
        summary = json.loads((self.root / "target/harness-e2e-campaign/execution-summary.json").read_text())
        self.assertEqual(summary, {"campaigns": [{"campaign": "pr-r01"}, {"campaign": "smoke-r01"}]})

    def test_fixtures_check_out_what_the_groups_start_from_with_a_token_only_for_private_sources(self):
        contracts = self.root / "target/harness-e2e-contract/contracts"
        contracts.mkdir(parents=True)
        # Each group once, in order, whatever the matrix repeats.
        groups = ["case-minimal-path", "case-registry-implementation", "case-trending-topics-build",
                  "case-kanban-board", "case-registry-verification", "case-registry-implementation"]
        # The fixture repositories' heads, as preparation resolved them once
        # for every group.
        kanban, fixture = "c" * 40, "d" * 40
        (contracts / "resolution.json").write_text(json.dumps({
            "matrix": {"include": [{"group_id": group} for group in groups]},
            "template": {"id": "harness", "revision": "a" * 40},
            "fixture_revisions": {"kanban-e2e-fixture": kanban, "e2e-fixture": fixture}}))
        # Logs each call and whether it carried credentials; a fetch leaves
        # the commit it fetched as the checkout's HEAD.
        git = self.directory / "bin/git"
        git.parent.mkdir()
        git.write_text(textwrap.dedent("""\
            #!/usr/bin/env bash
            printf 'git %s|%s\\n' "$*" "${GIT_CONFIG_VALUE_0:+$GIT_CONFIG_KEY_0}" >>"$FAKE_LOG"
            case "$1" in
              init) mkdir -p "$3/.git" ;;
              clone) mkdir -p "${@: -1}/.git" ;;
              -C)
                case "$3" in
                  fetch) printf '%s' "${@: -1}" >"$2/.git/fetched" ;;
                  rev-parse) cat "$2/.git/fetched" ;;
                esac
                ;;
            esac
        """))
        git.chmod(0o755)
        environment = {"PATH": f"{git.parent}:{os.environ['PATH']}", "GITHUB_TOKEN": "ghs_fixture"}
        result = self.executor("prepare", "fixtures", env=environment)
        self.assertEqual(result.returncode, 0, result.stderr)
        header = "http.https://github.com/.extraheader"
        registry = "662eb87c1bdbb395f36264d5d26bf823e2ace783"
        trending = "3ee24f7ace3c014db35423f14939ad3f6ce0c3d2"
        verification = re.search(r"^REGISTRY_VERIFICATION_REVISION=([0-9a-f]{40})$",
                                 (ROOT / "scripts/executor.sh").read_text(), re.M)[1]
        self.assertEqual(self.log.read_text().splitlines(), [
            "git init -q target/kanban-fixture|",
            f"git -C target/kanban-fixture fetch -q https://github.com/iii-hq/kanban-e2e-fixture.git {kanban}|",
            "git -C target/kanban-fixture checkout -q --detach FETCH_HEAD|",
            # The bootstrap holds HEAD to main: main is the commit named.
            "git -C target/kanban-fixture update-ref refs/heads/main HEAD|",
            "git init -q target/registry-sources/registry|" + header,
            f"git -C target/registry-sources/registry fetch -q --depth 1 https://github.com/iii-hq/registry.git {registry}|{header}",
            "git -C target/registry-sources/registry checkout -q --detach FETCH_HEAD|" + header,
            "git init -q target/registry-sources/e2e-fixture|" + header,
            f"git -C target/registry-sources/e2e-fixture fetch -q --depth 1 https://github.com/iii-hq/e2e-fixture.git {fixture}|{header}",
            "git -C target/registry-sources/e2e-fixture checkout -q --detach FETCH_HEAD|" + header,
            # Verification reads the same Registry, and the pinned delivery, never the head.
            "git -C target/registry-sources/registry rev-parse HEAD|",
            "git init -q target/registry-verification-fixture|" + header,
            # With its history: a released runner still pinning an earlier
            # delivery fetches it from this checkout.
            f"git -C target/registry-verification-fixture fetch -q https://github.com/iii-hq/e2e-fixture.git {verification}|{header}",
            "git -C target/registry-verification-fixture checkout -q --detach FETCH_HEAD|" + header,
            "git init -q target/trending-topics-fixture|" + header,
            f"git -C target/trending-topics-fixture fetch -q --depth 1 https://github.com/iii-hq/e2e-fixture.git {trending}|{header}",
            "git -C target/trending-topics-fixture checkout -q --detach FETCH_HEAD|" + header,
            "git init -q target/execution-template|",
            f"git -C target/execution-template fetch -q --depth 1 https://github.com/iii-hq/templates.git {'a' * 40}|",
            "git -C target/execution-template checkout -q --detach FETCH_HEAD|",
        ])
        self.assertNotIn("ghs_fixture", self.log.read_text())
        # Again, for one group: a commit already checked out stays.
        self.log.write_text("")
        result = self.executor("prepare", "fixtures", env={
            **environment, "HARNESS_E2E_CAMPAIGN_GROUP_ID": "case-registry-implementation"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([line for line in self.log.read_text().splitlines() if "rev-parse" not in line], [])
        # A head preparation could not resolve and no pin replaced leaves the
        # group on the branch, checked out anew, as before.
        (contracts / "resolution.json").write_text(json.dumps({
            "matrix": {"include": [{"group_id": "case-registry-implementation"}]}}))
        self.log.write_text("")
        result = self.executor("prepare", "fixtures", env=environment)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([line for line in self.log.read_text().splitlines() if "rev-parse" not in line], [
            "git clone -q --depth 1 https://github.com/iii-hq/e2e-fixture.git target/registry-sources/e2e-fixture|" + header,
        ])
        # A Kanban group never does: preparation names its commit, the head
        # or the pin, and without one there is nothing to check out.
        (contracts / "resolution.json").write_text(json.dumps({
            "matrix": {"include": [{"group_id": "case-kanban-board"}]}}))
        self.log.write_text("")
        result = self.executor("prepare", "fixtures", env=environment)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("preparation named no kanban-e2e-fixture commit", result.stderr)
        self.assertNotIn("kanban-e2e-fixture.git", self.log.read_text())

    def test_a_checkout_that_fails_is_tried_again(self):
        contracts = self.root / "target/harness-e2e-contract/contracts"
        contracts.mkdir(parents=True)
        (contracts / "resolution.json").write_text(json.dumps({
            "matrix": {"include": [{"group_id": "case-linkly-tutorial"}]},
            "template": {"id": "linkly-agentic", "revision": "b" * 40}}))
        # The first fetch answers a 5xx; the next one works.
        git = self.directory / "bin/git"
        git.parent.mkdir()
        git.write_text(textwrap.dedent("""\
            #!/usr/bin/env bash
            printf 'git %s\\n' "$*" >>"$FAKE_LOG"
            case "$1" in
              init) mkdir -p "$3/.git" ;;
              -C)
                if [[ "$3" == fetch && ! -f "$FAKE_STATE_FAILED" ]]; then
                  touch "$FAKE_STATE_FAILED"
                  echo "error: RPC failed; HTTP 502" >&2
                  exit 128
                fi
                ;;
            esac
        """))
        git.chmod(0o755)
        result = self.executor("prepare", "fixtures", env={
            "PATH": f"{git.parent}:{os.environ['PATH']}",
            "FAKE_STATE_FAILED": str(self.directory / "failed-once")})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("checking out iii-hq/templates failed (try 1 of 3)", result.stderr)
        fetches = [line for line in self.log.read_text().splitlines() if " fetch " in line]
        self.assertEqual(len(fetches), 2)

    def test_a_group_clones_its_fixture_repositories_from_the_checkouts(self):
        (self.root / "scripts/run_exact_stack_group.sh").write_text(
            'env | grep ^GIT_CONFIG_ | sort >>"$FAKE_LOG"\n')
        for group, expected in (
            ("case-registry-implementation", [
                "GIT_CONFIG_COUNT=2",
                f"GIT_CONFIG_KEY_0=url.file://{self.root}/target/registry-sources/registry.insteadOf",
                f"GIT_CONFIG_KEY_1=url.file://{self.root}/target/registry-sources/e2e-fixture.insteadOf",
                "GIT_CONFIG_VALUE_0=https://github.com/iii-hq/registry.git",
                "GIT_CONFIG_VALUE_1=https://github.com/iii-hq/e2e-fixture.git",
            ]),
            ("case-registry-verification", [
                "GIT_CONFIG_COUNT=2",
                f"GIT_CONFIG_KEY_0=url.file://{self.root}/target/registry-sources/registry.insteadOf",
                f"GIT_CONFIG_KEY_1=url.file://{self.root}/target/registry-verification-fixture.insteadOf",
                "GIT_CONFIG_VALUE_0=https://github.com/iii-hq/registry.git",
                "GIT_CONFIG_VALUE_1=https://github.com/iii-hq/e2e-fixture.git",
            ]),
            ("case-trending-topics-build", [
                "GIT_CONFIG_COUNT=1",
                f"GIT_CONFIG_KEY_0=url.file://{self.root}/target/trending-topics-fixture.insteadOf",
                "GIT_CONFIG_VALUE_0=git@github.com:iii-hq/e2e-fixture.git",
            ]),
            ("case-minimal-path", []),
        ):
            with self.subTest(group=group):
                self.log.write_text("")
                result = self.executor("group", env={"HARNESS_E2E_CAMPAIGN_GROUP_ID": group})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.log.read_text().splitlines(), expected)

    def daemon_fakes(self, launcher):
        """A dockerd that runs until TERM, a docker that answers once it is
        up, a setpriv that logs how it was called and runs the rest; the
        cgroup tree and certs.d the group writes are under the test's
        directory."""
        bin_dir = self.directory / "bin"
        bin_dir.mkdir()
        state = self.directory / "daemon-up"
        for name, body in {
            "dockerd": f"""\
                echo "dockerd $* as $(id -u) telemetry=${{III_TELEMETRY_ENABLED:-on}}" >>"$FAKE_LOG"
                grep SigIgn /proc/self/status | sed 's/^/dockerd /' >>"$FAKE_LOG"
                [[ -z "${{FAKE_DOCKERD_FAILS:-}}" ]] || {{ echo "failed to start daemon: no iptables"; exit 1; }}
                touch {state}
                if [[ -n "${{FAKE_DOCKERD_HANGS:-}}" ]]; then
                  echo $$ >"$FAKE_DOCKERD_HANGS"
                  trap '' TERM
                  exec sleep 300
                fi
                trap 'echo "dockerd stopped" >>"$FAKE_LOG"; rm -f {state}; kill $sleeper; exit 0' TERM
                sleep 60 & sleeper=$!
                wait
            """,
            "docker": f'[[ "$1" == version && -f {state} ]]\n',
            "setpriv": """\
                echo "setpriv $*" >>"$FAKE_LOG"
                while [[ "$1" == --* ]]; do [[ "$1" == --clear-groups ]] && shift || shift 2; done
                exec "$@"
            """,
        }.items():
            (bin_dir / name).write_text("#!/usr/bin/env bash\n" + textwrap.dedent(body))
            (bin_dir / name).chmod(0o755)
        (self.root / "scripts/run_exact_stack_group.sh").write_text(textwrap.dedent(launcher))
        self.cgroup = self.directory / "cgroup"
        self.certs = self.directory / "certs.d"
        executor = self.root / "scripts/executor.sh"
        for path, stand_in in (("/sys/fs/cgroup", self.cgroup), ("/etc/docker/certs.d", self.certs)):
            self.assertIn(path, executor.read_text())
            executor.write_text(executor.read_text().replace(path, str(stand_in)))
        return {"PATH": f"{bin_dir}:{os.environ['PATH']}", "HARNESS_E2E_EXECUTOR_USER": "4321:1234",
                "HARNESS_E2E_CAMPAIGN_GROUP_ID": "case-minimal-path"}

    def test_a_group_starts_its_own_docker_daemon_runs_as_the_user_and_stops_the_daemon_after(self):
        env = self.daemon_fakes("""\
            echo "group ran as the user telemetry=${III_TELEMETRY_ENABLED:-on} own docker=${HARNESS_E2E_OWN_DOCKER:-}" >>"$FAKE_LOG"
            grep SigIgn /proc/self/status | sed 's/^/group /' >>"$FAKE_LOG"
            sh -c 'grep SigIgn /proc/self/status' | sed 's/^/group child /' >>"$FAKE_LOG"
            exit 3
        """)
        # The image's environment (its telemetry switch, say) reaches the
        # daemon and the group alike.
        result = self.executor("group", env={**env, "III_TELEMETRY_ENABLED": "false"})
        # The group's status is the phase's.
        self.assertEqual(result.returncode, 3, result.stderr)
        lines = self.log.read_text().splitlines()
        # Started in the background, yet with SIGINT and SIGQUIT (0x6) at
        # their default action: the group's own traps and every process it
        # starts see them as on a runner.
        for owner in ("dockerd", "group", "group child"):
            ignored = next(line for line in lines if line.startswith(f"{owner} SigIgn:"))
            self.assertEqual(int(ignored.split()[-1], 16) & 0x6, 0, ignored)
        # The group keeps no supplementary group but KVM's, where the host has it.
        groups = f"--groups {os.stat('/dev/kvm').st_gid}" if os.path.exists("/dev/kvm") else "--clear-groups"
        self.assertEqual([line for line in lines if "SigIgn" not in line], [
            f"dockerd --group 1234 as {os.getuid()} telemetry=false",
            f"setpriv --reuid 4321 --regid 1234 {groups} env --default-signal=INT,QUIT "
            "HARNESS_E2E_OWN_DOCKER=1 bash scripts/run_exact_stack_group.sh",
            # Its launcher knows every container of that daemon is the group's.
            "group ran as the user telemetry=false own docker=1",
            "dockerd stopped",
        ])

    def test_the_lookout_group_runs_as_the_user_without_a_docker_daemon(self):
        env = self.daemon_fakes('echo "group ran own docker=${HARNESS_E2E_OWN_DOCKER:-}" >>"$FAKE_LOG"; exit 3\n')
        result = self.executor("group", env={**env, "HARNESS_E2E_CAMPAIGN_GROUP_ID": "case-lookout-build"})
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertEqual(self.log.read_text().splitlines(), [
            "setpriv --reuid 4321 --regid 1234 --clear-groups bash scripts/run_exact_stack_group.sh",
            "group ran own docker=",
        ])

    def test_a_confined_group_gets_a_runtime_directory_of_its_own_before_it_runs(self):
        """HARNESS_E2E_SUBJECT_CONFINEMENT: root makes the directory the
        launcher builds the runtime tree in, for the group's user alone,
        with a daemon or without."""
        env = self.daemon_fakes('echo "group ran parent=${HARNESS_E2E_RUNTIME_PARENT:-}" >>"$FAKE_LOG"\n')
        install = self.directory / "bin/install"
        install.write_text('#!/usr/bin/env bash\necho "install $*" >>"$FAKE_LOG"\n')
        install.chmod(0o755)
        made = "install -d -m 700 -o 4321 -g 1234 /var/lib/harness-e2e"
        for group in ("case-lookout-build", "case-plain-answer"):
            with self.subTest(group=group):
                self.log.write_text("")
                result = self.executor("group", env={**env, "HARNESS_E2E_CAMPAIGN_GROUP_ID": group,
                                                     "HARNESS_E2E_SUBJECT_CONFINEMENT": "landlock"})
                self.assertEqual(result.returncode, 0, result.stderr)
                lines = self.log.read_text().splitlines()
                self.assertLess(lines.index(made), lines.index("group ran parent=/var/lib/harness-e2e"), lines)

    def test_a_group_started_as_the_caller_runs_without_a_docker_daemon(self):
        env = self.daemon_fakes('echo "group ran own docker=${HARNESS_E2E_OWN_DOCKER:-}" >>"$FAKE_LOG"; exit 3\n')
        result = self.executor("group", env={**env, "HARNESS_E2E_EXECUTOR_USER": ""})
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertEqual(self.log.read_text().splitlines(), ["group ran own docker="])

    def test_a_group_moves_its_processes_into_a_leaf_cgroup_before_its_daemon_starts(self):
        env = self.daemon_fakes('echo "group ran" >>"$FAKE_LOG"\n')
        self.cgroup.mkdir()
        (self.cgroup / "cgroup.controllers").write_text("cpuset cpu memory pids\n")
        (self.cgroup / "cgroup.procs").write_text("1\n7\n")
        (self.cgroup / "cgroup.subtree_control").write_text("")
        result = self.executor("group", env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.cgroup / "init/cgroup.procs").read_text(), "1\n7\n")
        self.assertEqual((self.cgroup / "cgroup.subtree_control").read_text(), "+cpuset +cpu +memory +pids\n")
        # Controllers it cannot hand down fail the group before anything ran.
        self.log.write_text("")
        (self.cgroup / "cgroup.subtree_control").unlink()
        (self.cgroup / "cgroup.subtree_control").mkdir()
        result = self.executor("group", env=env)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.log.read_text(), "")

    def test_a_groups_daemon_pulls_through_the_mirrors_it_is_given(self):
        env = self.daemon_fakes("exit 0\n")
        (self.directory / "glob-me").touch()
        result = self.executor("group", env={**env, "HARNESS_E2E_REGISTRY_MIRRORS":
                                             "mcr.microsoft.com=http://172.17.0.1:5001 * ../etc=http://x "
                                             'quay.io=http://x"y docker.io=http://172.17.0.1:5000'})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(sorted(path.relative_to(self.certs).as_posix() for path in self.certs.rglob("*")),
                         ["docker.io", "docker.io/hosts.toml", "mcr.microsoft.com", "mcr.microsoft.com/hosts.toml"])
        self.assertEqual((self.certs / "mcr.microsoft.com/hosts.toml").read_text(),
                         'server = "https://mcr.microsoft.com"\n'
                         '[host."http://172.17.0.1:5001"]\n  capabilities = ["pull", "resolve"]\n')
        self.assertEqual((self.certs / "docker.io/hosts.toml").read_text().splitlines()[:2],
                         ['server = "https://registry-1.docker.io"', '[host."http://172.17.0.1:5000"]'])
        # Anything else is said and skipped, never globbed.
        for entry in ("*", "../etc=http://x", 'quay.io=http://x"y'):
            self.assertIn(f"::warning::ignoring registry mirror '{entry}'", result.stderr)
        self.assertNotIn("glob-me", result.stderr)

    def test_a_group_whose_daemon_does_not_start_never_runs(self):
        result = self.executor("group", env={**self.daemon_fakes('echo "group ran" >>"$FAKE_LOG"\n'),
                                             "FAKE_DOCKERD_FAILS": "1"})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("failed to start daemon: no iptables", result.stderr)
        self.assertIn("the group's Docker daemon did not start", result.stderr)
        self.assertNotIn("group ran", self.log.read_text())

    def test_a_daemon_that_hangs_on_its_way_out_is_killed(self):
        env = self.daemon_fakes("exit 0\n")
        pid = self.directory / "dockerd.pid"
        started = time.monotonic()
        result = self.executor("group", env={**env, "FAKE_DOCKERD_HANGS": str(pid)})
        self.assertEqual(result.returncode, 0, result.stderr)
        # It ignores TERM: 30 s, then KILL.
        self.assertGreater(time.monotonic() - started, 29)
        self.assertLess(time.monotonic() - started, 45)
        self.assertFalse(Path(f"/proc/{pid.read_text().strip()}").exists())

    def test_a_stopped_group_stops_its_stack_before_its_daemon(self):
        env = self.daemon_fakes("""\
            trap 'echo "stack down" >>"$FAKE_LOG"; kill $sleeper; exit 143' TERM
            echo "group started" >>"$FAKE_LOG"
            sleep 30 & sleeper=$!
            wait
        """)
        executor = subprocess.Popen(["bash", str(self.root / "scripts/executor.sh"), "group"], cwd=self.directory,
                                    env={**os.environ, "FAKE_LOG": str(self.log), "TMPDIR": str(self.directory),
                                         **env},
                                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        deadline = time.monotonic() + 10
        while "group started" not in self.log.read_text() and time.monotonic() < deadline:
            time.sleep(0.05)
        executor.send_signal(signal.SIGTERM)
        self.assertEqual(executor.wait(timeout=10), 143)
        executor.stdout.close()
        executor.stderr.close()
        self.assertEqual([line for line in self.log.read_text().splitlines() if "SigIgn" not in line][-3:],
                         ["group started", "stack down", "dockerd stopped"])

    def test_package_hashes_each_root_beside_its_contract(self):
        result = self.executor("package", '{"job":"group"}', "target/a", "target/b")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.log.read_text().splitlines(), [
            f"campaign package --root target/{root} --contract target/{root}/stack-lock.json "
            f'--workflow {{"job":"group"}} --output target/{root}/bundle-manifest.json'
            for root in ("a", "b")
        ])
        self.assertEqual(self.executor("package", '{"job":"group"}').returncode, 2)

    def test_an_unknown_phase_says_how_to_call_it(self):
        result = self.executor("assemble")
        self.assertEqual(result.returncode, 2)
        self.assertIn("usage: executor.sh", result.stderr)


if __name__ == "__main__":
    unittest.main()
