import base64
import hashlib
import importlib.util
import io
import json
import os
import subprocess
import tempfile
import textwrap
import time
import unittest
import unittest.mock
from pathlib import Path


ROOT = Path(__file__).parents[2]
SCRIPT = ROOT / "scripts" / "exact_stack_campaign.py"
RUNNER_SCRIPT = ROOT / "scripts" / "run_exact_stack_group.sh"
WORKFLOW = ROOT / ".github" / "workflows" / "exact-stack-e2e.yml"
SPEC = importlib.util.spec_from_file_location("exact_stack_campaign", SCRIPT)
assert SPEC and SPEC.loader
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)

import yaml

def declared_base():
    """The Compose project of the default stack, as an execution starts from it."""
    return MODULE.declared_base()


def campaign_contract(versions: dict[str, str] | None = None):
    versions = versions or {"harness": "1.9.0", "state": "0.22.1"}
    target_workers = sorted(versions)
    roots = [
        {"worker": "harness-e2e", "version": "0.6.0-experimental", "role": "runner"},
        {"worker": "fp", "version": "0.2.6", "role": "runtime"},
        {"worker": "harness", "version": versions["harness"], "role": "target"},
    ]
    nodes = []
    all_versions = {**versions, "fp": "0.2.6", "harness-e2e": "0.6.0-experimental"}
    for worker, version in sorted(all_versions.items()):
        nodes.append(
            {
                "worker": worker,
                "version": version,
                "kind": "binary",
                "artifact": {
                    "target": "x86_64-unknown-linux-gnu",
                    "url": f"https://registry.example/{worker}/{version}",
                    "sha256": f"sha256:{len(nodes) + 1:064x}",
                },
            }
        )
    edges = sorted(
        [{"from": "harness", "to": worker} for worker in target_workers if worker != "harness"]
        + [{"from": "harness-e2e", "to": "state"}],
        key=lambda edge: (edge["from"], edge["to"]),
    )
    graph = {"roots": roots, "nodes": nodes, "edges": edges}
    return {
        "schema": "rc-e2e/v2",
        "campaign_id": "11111111-1111-4111-8111-111111111111",
        "execution_id": "22222222-2222-4222-8222-222222222222",
        "attempt": 1,
        "idempotency_key": f"rc:e2e:{'a' * 64}",
        "stack_revision": "b" * 40,
        "orchestration": {**graph, "graph_sha256": MODULE.canonical_sha256(graph)},
        "runtime": {
            "cli": {
                "version": "0.23.0-rc.4",
                "target": "x86_64-unknown-linux-gnu",
                "asset": "iii-x86_64-unknown-linux-gnu.tar.gz",
                "sha256": f"sha256:{'6' * 64}",
            }
        },
        "security": {"oidc_audience": "release-control-harness-e2e"},
        "suite": {
            "id": "daily",
            "label": "Daily campaign",
            "lane": "daily",
            "seed": 4404,
            "progress_interval_seconds": 15,
            "subject": {"provider": "deepseek", "model": "deepseek-v4-flash"},
            "groups": [
                {
                    "id": "daily-core",
                    "execution_kind": "harness_turn",
                    "scenarios": ["direct_answer"],
                    "runs": 1,
                    "technical_retries": 1,
                },
            ],
        },
    }


def catalog():
    return {
        "schema": "e2e-scenario-catalog",
        "runner": {
            "name": "harness-e2e",
            "version": "0.6.0-experimental",
            "revision": "e" * 40,
        },
        "catalog_sha256": f"sha256:{'f' * 64}",
        "scenarios": [
            {
                "scenario_id": "direct_answer",
                "behavior_sha256": "sha256:" + "c" * 64,
                "case_id": "direct_answer:4404",
                "seed": 4404,
                "inputs_sha256": f"sha256:{'1' * 64}",
                "contract_sha256": f"sha256:{'2' * 64}",
            }
        ],
    }


# The browser as `compose::add` writes it when the runner's graph brings it.
COMPOSE_ADDED_BROWSER = """\
  # added by compose::add
  browser:
    worker: package://api.workers.iii.dev/browser
    version: 0.3.6
"""


def lock_of(versions: dict[str, str]):
    """A worker-compose.lock resolving each package to one version, with the
    registry host Compose records."""
    return {"version": 1, "containers": {
        worker: {"worker": f"package://api.workers.iii.dev/{worker}", "requested": "latest", "resolved": {
            "name": worker, "version": version, "type": "binary",
            "artifacts": {"x86_64-unknown-linux-gnu": {"sha256": "0" * 64, "url": f"https://registry.example/{worker}"}},
        }}
        for worker, version in versions.items()
    }}


class ReleaseControlCampaignTest(unittest.TestCase):
    def test_execution_template_is_global_without_changing_scenarios_or_agent_admission(self):
        contract = campaign_contract()
        baseline = MODULE.materialize_request(contract, catalog(), group_id="daily-core")
        contract["runtime"]["template"] = {
            "id": "harness", "repository": "iii-hq/templates", "ref": "main", "revision": "c" * 40,
        }
        MODULE.validate_contract(contract)
        selected = MODULE.materialize_request(contract, catalog(), group_id="daily-core")
        self.assertEqual(selected["scenarios"], baseline["scenarios"])
        self.assertNotIn("agent", selected)
        contract["suite"]["agent_profile"] = "tech-lead"
        self.assertEqual(MODULE.materialize_request(contract, catalog(), group_id="daily-core")["agent"], "tech-lead")
        # Where a template comes from is the stack's choice, not a rule here.
        for field, value in [("revision", "0123abc"), ("repository", "other/repo"), ("ref", "feature")]:
            chosen = json.loads(json.dumps(contract))
            chosen["runtime"]["template"][field] = value
            with self.subTest(field=field):
                MODULE.validate_contract(chosen)
        # The groups check the template out at its revision: it has to be there.
        del contract["runtime"]["template"]["revision"]
        with self.assertRaisesRegex(ValueError, "revision"):
            MODULE.validate_contract(contract)

    def test_local_workers_and_named_package_instances_survive_scaffolding(self):
        contract = campaign_contract()
        template = {"containers": {
            "subject": {"worker": "package://harness", "version": "latest"},
            "link": {"worker": "path://./link", "scripts": {"run": "pnpm dev"}},
        }}
        project = MODULE.project_scaffold(contract, "project-one", Path("/data"), {}, {}, template)
        self.assertNotIn("harness", project["containers"])
        self.assertEqual(project["containers"]["subject"]["version"], "latest")
        self.assertEqual(project["containers"]["link"], {**template["containers"]["link"], "environment": {"III_TELEMETRY_ENABLED": "false"}})
        template["containers"]["link"]["worker"] = "path://../elsewhere"
        with self.assertRaisesRegex(ValueError, "inside its project"):
            MODULE.project_scaffold(contract, "project-one", Path("/data"), {}, {}, template)

    def test_no_container_gets_a_credential_in_its_environment(self):
        """No worker, the runner included, is started with a key or an env
        file: the stack's `secrets` vault holds them, the router and the
        Typesafe judge get `secret://` references, which are not secrets.
        A template's own `./.env` reference goes too. Values are synthetic."""
        contract = campaign_contract({
            "harness": "1.9.0", "state": "0.22.1", "llm-router": "1.4.0", "provider-deepseek": "0.1.0",
        })
        template = {"containers": {
            "harness": {"worker": "package://harness", "env_file": ["./.env"]},
            "shell": {"worker": "package://shell", "env_file": ["./.env"]},
            "state": {"worker": "package://state"},
            "fp": {"worker": "package://fp", "env_file": ["./.env"]},
            "secrets": {"worker": "package://secrets", "env_file": ["./.env"]},
            "llm-router": {"worker": "package://llm-router", "env_file": ["./.env"],
                           "config_override": {"providers": {"deepseek": {"max_tokens": 4096}}}},
            "provider-deepseek": {"worker": "package://provider-deepseek"},
            "provider-openai": {"worker": "package://provider-openai"},
            "judge-typesafe": {"worker": "package://judge-typesafe"},
        }}
        with tempfile.TemporaryDirectory() as directory:
            private = Path(directory) / "secrets" / "all.env"
            private.parent.mkdir()
            private.write_text("".join(f"{name}=synthetic-{name.lower()}-0123456789\n" for name in
                                       ("DEEPSEEK_API_KEY", "TYPESAFE_API_KEY", "ZAI_API_KEY")))
            project = MODULE.project_scaffold(contract, "project-one", Path("/data"),
                str(private), {}, template, {"shell": "ide"}, profile_root=Path("/isolated/project"))
            containers = project["containers"]
            self.assertIn("harness-e2e", containers)  # the runner is added, never assumed
            self.assertIn("iii-directory", containers)  # born in the scaffold
            self.assertEqual([name for name, container in containers.items() if "env_file" in container], [])
            # Only providers the stack runs and the group received a key for;
            # the stack's own settings for one stay.
            self.assertEqual(containers["llm-router"]["config_override"], {"providers": {"deepseek": {
                "max_tokens": 4096, "api_key": "secret://DEEPSEEK_API_KEY"}}})
            self.assertEqual(containers["judge-typesafe"]["config_override"], {"api_key": "secret://TYPESAFE_API_KEY"})
            # The master key and the staging file the import reads, outside the project.
            self.assertEqual(containers["secrets"]["config_override"], {
                "key_file": str(private.parent / "vault.key"), "env_file": str(private)})
            self.assertNotIn("synthetic-", yaml.safe_dump(project))
            self.assertEqual(sorted(path.name for path in private.parent.iterdir()), ["all.env"])
            self.assertEqual(MODULE.vault_grants(containers, MODULE.package_identity(contract),
                                                 MODULE.read_env_file(private)), {
                "DEEPSEEK_API_KEY": ["llm-router"], "TYPESAFE_API_KEY": ["judge-typesafe"]})
        directory = containers["iii-directory"]["config_override"]
        self.assertFalse(directory["auto_download"])
        self.assertEqual(directory["agents_folder"], "/isolated/project/agents")
        with self.assertRaisesRegex(ValueError, "must be absolute"):
            MODULE.project_scaffold(contract, "project-one", Path("/data"), "relative/.env", {}, template)

    def test_a_stack_without_a_secrets_worker_fails_closed_rather_than_keyless(self):
        """A reference no vault can answer would leave the provider keyless:
        the group stops, naming the keys, before anything runs."""
        package_of = MODULE.package_identity(campaign_contract())
        containers = {
            "llm-router": {"worker": "package://llm-router",
                           "config_override": {"providers": {"zai": {"api_key": "secret://ZAI_API_KEY"}}}},
            "judge-typesafe": {"worker": "package://judge-typesafe",
                               "config_override": {"api_key": "secret://TYPESAFE_API_KEY"}},
        }
        received = {"TYPESAFE_API_KEY", "ZAI_API_KEY"}
        with self.assertRaisesRegex(ValueError, "no secrets worker to hold TYPESAFE_API_KEY, ZAI_API_KEY"):
            MODULE.vault_grants(containers, package_of, received)
        self.assertEqual(MODULE.vault_grants({"llm-router": {"worker": "package://llm-router"}}, package_of, received), {})
        # A provider the group has a key for, and no router to hand it over: keyless all the same.
        lone = {"provider-deepseek": {"worker": "package://provider-deepseek"}, "secrets": {"worker": "package://secrets"}}
        with self.assertRaisesRegex(ValueError, "no llm-router to hand DEEPSEEK_API_KEY"):
            MODULE.vault_grants(lone, package_of, {"DEEPSEEK_API_KEY"})
        self.assertEqual(MODULE.vault_grants(lone, package_of, set()), {})  # no key, nothing to hand

    def test_assembly_freezes_no_vault_path(self):
        """The assembled stack is frozen into the contract: a per-attempt key
        file or a reference has no place in it, nor has an env file."""
        contract = campaign_contract()
        contract["runtime"]["compose"] = {"containers": {
            "harness-e2e": {"worker": "package://harness-e2e"},
            "llm-router": {"worker": "package://llm-router"},
            "provider-deepseek": {"worker": "package://provider-deepseek"},
            "secrets": {"worker": "package://secrets"},
        }}
        with tempfile.TemporaryDirectory() as directory:
            private = Path(directory) / "all.env"
            private.write_text("DEEPSEEK_API_KEY=synthetic-deepseek-0123456789\n")
            project = MODULE.project_scaffold(contract, "project-one", Path("/data"), str(private), {},
                                              assembling=True)
        text = yaml.safe_dump(project)
        for absent in ("env_file", "key_file", "secret://", str(private)):
            self.assertNotIn(absent, text)

    def test_a_consumer_born_after_the_scaffold_is_scoped_before_the_runs(self):
        """`compose::add` writes the graph's workers with no reference: the
        router or judge it brings gets its `secret://` reference, and the
        vault its key file, before the runs; nothing gets an env file. The
        browser the runner's graph brings has its prompt guidance turned off."""
        compose = {"containers": {
            "harness-e2e": {"worker": "package://harness-e2e", "env_file": ["PRIVATE"]},
            "llm-router": {"worker": "package://api.workers.iii.dev/llm-router"},
            "secrets": {"worker": "package://api.workers.iii.dev/secrets"},
            "provider-deepseek": {"worker": "package://provider-deepseek"},
            "ide": {"worker": "package://ide"},
        }}
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            private = root / "secrets/all.env"
            private.parent.mkdir()
            private.write_text("DEEPSEEK_API_KEY=synthetic-deepseek-0123456789\nZAI_API_KEY=synthetic-zai-0123456789\n")
            file = root / "project/worker-compose.yaml"
            file.parent.mkdir()
            file.write_text(yaml.safe_dump(compose, sort_keys=False) + COMPOSE_ADDED_BROWSER)
            contract = root / "contract.json"
            contract.write_text(json.dumps(campaign_contract()))
            scope = ["python3", str(SCRIPT), "scope-credentials", "--contract", str(contract),
                     "--compose", str(file), "--env-file", str(private)]
            first = subprocess.run(scope, capture_output=True, text=True)
            self.assertEqual(first.returncode, 0, first.stderr)
            self.assertEqual(first.stdout.split(), ["harness-e2e", "llm-router", "secrets", "browser"])
            scoped = yaml.safe_load(file.read_text())["containers"]
            self.assertEqual([name for name, container in scoped.items() if "env_file" in container], [])
            self.assertEqual(scoped["llm-router"]["config_override"],
                             {"providers": {"deepseek": {"api_key": "secret://DEEPSEEK_API_KEY"}}})
            self.assertEqual(scoped["secrets"]["config_override"]["key_file"], str(root / "secrets/vault.key"))
            self.assertEqual(scoped["browser"]["config_override"], {"scrapling": {"inject_guidance": False}})
            for name in ("provider-deepseek", "ide", "harness-e2e"):
                self.assertNotIn("config_override", scoped[name])
            self.assertNotIn("synthetic-", file.read_text())
            again = subprocess.run(scope, capture_output=True, text=True)
            self.assertEqual((again.returncode, again.stdout), (0, ""))

    def test_the_guidance_switch_lands_where_the_browser_reads_it(self):
        """browser reads its config flat or under a `browser:` wrapper and
        fills every key it is not given; a null section is an empty one."""
        self.assertEqual(MODULE.compose_added("containers:\n  harness:\n    worker: package://harness\n"
                                              + COMPOSE_ADDED_BROWSER), {"browser"})
        off = {"inject_guidance": False}
        cases = [
            (None, {"scrapling": off}),
            ({"scrapling": None}, {"scrapling": off}),
            ({"headless": True, "scrapling": {"max_sessions": 2}},
             {"headless": True, "scrapling": {"max_sessions": 2, **off}}),
            ({"browser": {"headless": True}}, {"browser": {"headless": True, "scrapling": off}}),
            ({"browser": {"scrapling": None}}, {"browser": {"scrapling": off}}),
        ]
        for before, after in cases:
            with self.subTest(before=before):
                containers = {"browser": {"worker": "package://api.workers.iii.dev/browser", "config_override": before}}
                self.assertEqual(MODULE.quiet_browser(containers, {"browser"}), ["browser"])
                self.assertEqual(containers["browser"]["config_override"], after)
                self.assertEqual(MODULE.quiet_browser(containers, {"browser"}), [])  # already off
        containers = {"web": {"worker": "package://browser"}, "state": {"worker": "package://state"}}
        self.assertEqual(MODULE.quiet_browser(containers, {"state"}), [])
        self.assertEqual(containers, {"web": {"worker": "package://browser"}, "state": {"worker": "package://state"}})

    def test_a_browser_the_stack_declares_keeps_its_settings(self):
        """The Harness A/B arms declare browser 0.2.31 next to harness 1.8.x,
        guidance and all, and must stay comparable with the arms recorded
        before. A browser the stack or template declares is not one
        compose::add wrote: the scaffold and the scoping after it leave it be."""
        contract, _ = self.pinned_contract()
        containers = contract["runtime"]["compose"]["containers"]
        containers["browser"] = {"worker": "package://browser", "version": "0.2.31",
                                 "config_override": {"scrapling": {"max_sessions": 2}}}
        containers["harness-e2e"]["start_after"] = ["browser"]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            private = root / "all.env"
            private.write_text("DEEPSEEK_API_KEY=synthetic-deepseek-0123456789\n")
            project = MODULE.project_scaffold(contract, "project-one", Path("/data"), str(private), {})
            self.assertEqual(project["containers"]["browser"]["config_override"], {"scrapling": {"max_sessions": 2}})
            file = root / "worker-compose.yaml"
            file.write_text(yaml.safe_dump(project, sort_keys=False))
            before = file.read_text()
            (root / "contract.json").write_text(json.dumps(contract))
            result = subprocess.run(
                ["python3", str(SCRIPT), "scope-credentials", "--contract", str(root / "contract.json"),
                 "--compose", str(file), "--env-file", str(private)], capture_output=True, text=True)
            self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "", ""))
            self.assertEqual(file.read_text(), before)

    def test_workers_built_from_commits_keep_their_credentials_under_any_container_name(self):
        """A runner, a provider and a router under names of their own: the
        contract, not the name, says which package each is, and the vault's
        consumer is the name the router runs under."""
        contract = campaign_contract()
        contract["runtime"]["compose"] = {"containers": {
            "e2e": {"worker": "path:///builds/harness-e2e-0123abc", "scripts": {"run": "./run"}},
            "model": {"worker": "path:///builds/provider-deepseek-0123abc", "scripts": {"run": "./run"}},
            "harness": {"worker": "package://harness", "version": "1.9.0"},
            "router": {"worker": "package://llm-router", "version": "1.5.0"},
            "vault": {"worker": "package://secrets", "version": "0.2.3"},
        }}
        contract["runtime"]["commits"] = {
            "e2e": {"worker": "harness-e2e", "commit": "0123abc" * 5},
            "model": {"worker": "provider-deepseek", "commit": "0123abc" * 5},
        }
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            private = root / "all.env"
            private.write_text("DEEPSEEK_API_KEY=synthetic-deepseek-0123456789\nZAI_API_KEY=synthetic-zai-0123456789\n")
            project = MODULE.project_scaffold(contract, "project-one", Path("/data"), str(private), {})
            containers = project["containers"]
            self.assertNotIn("provider-deepseek", containers)  # the built one is the provider
            self.assertEqual([name for name, container in containers.items() if "env_file" in container], [])
            self.assertEqual(containers["router"]["config_override"],
                             {"providers": {"deepseek": {"api_key": "secret://DEEPSEEK_API_KEY"}}})
            self.assertIn("key_file", containers["vault"]["config_override"])
            self.assertEqual(MODULE.vault_grants(containers, MODULE.package_identity(contract),
                                                 MODULE.read_env_file(private)), {"DEEPSEEK_API_KEY": ["router"]})
            file = root / "worker-compose.yaml"
            file.write_text(yaml.safe_dump(project, sort_keys=False))
            before = file.read_text()
            (root / "contract.json").write_text(json.dumps(contract))
            result = subprocess.run(
                ["python3", str(SCRIPT), "scope-credentials", "--contract", str(root / "contract.json"),
                 "--compose", str(file), "--env-file", str(private)], capture_output=True, text=True)
            self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "", ""))
            self.assertEqual(file.read_text(), before)  # nothing to change, nothing restarted
            private.unlink()
            with self.assertRaises(FileNotFoundError):  # the file the group wrote is required
                MODULE.project_scaffold(contract, "project-one", Path("/data"), str(private), {})

    def test_vault_grants_name_keys_and_consumers_never_values(self):
        """What the launcher asks `secrets::import` for: a name, the source
        the worker re-reads it from, and who may resolve it. Never a value."""
        compose = {"containers": {
            "llm-router": {"worker": "package://llm-router",
                           "config_override": {"providers": {"deepseek": {"api_key": "secret://DEEPSEEK_API_KEY"}}}},
            "judge-typesafe": {"worker": "package://judge-typesafe",
                               "config_override": {"api_key": "secret://TYPESAFE_API_KEY"}},
            "secrets": {"worker": "package://secrets"},
        }}
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "contract.json").write_text(json.dumps(campaign_contract()))
            staging = root / "all.env"
            staging.write_text("DEEPSEEK_API_KEY=synthetic-deepseek-0123456789\n"
                               "TYPESAFE_API_KEY=synthetic-typesafe-0123456789\n")
            file = root / "worker-compose.yaml"
            file.write_text(yaml.safe_dump(compose))
            result = subprocess.run(
                ["python3", str(SCRIPT), "vault-grants", "--contract", str(root / "contract.json"),
                 "--compose", str(file), "--env-file", str(staging)],
                capture_output=True, text=True, env={**os.environ, "DEEPSEEK_API_KEY": "synthetic-deepseek-0123456789"})
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual([json.loads(line) for line in result.stdout.splitlines()], [
                {"name": "DEEPSEEK_API_KEY", "source": "dotenv", "consumers": ["llm-router"]},
                {"name": "TYPESAFE_API_KEY", "source": "dotenv", "consumers": ["judge-typesafe"]},
            ])
            self.assertNotIn("synthetic", result.stdout + result.stderr)
            del compose["containers"]["secrets"]
            file.write_text(yaml.safe_dump(compose))
            refused = subprocess.run(
                ["python3", str(SCRIPT), "vault-grants", "--contract", str(root / "contract.json"),
                 "--compose", str(file), "--env-file", str(staging)], capture_output=True, text=True)
            self.assertEqual(refused.returncode, 2)
            self.assertIn("no secrets worker to hold DEEPSEEK_API_KEY, TYPESAFE_API_KEY", refused.stdout)

    def test_the_readable_copies_check_names_where_and_which_never_the_value(self):
        """A value in a process environment or command line this user can
        open, or in a file under the roots, is found and named by place and
        variable; a login's own token where its provider must read it is
        accepted, not found; a value too short to look for is said so."""
        value, quoted = "synthetic-gate-deepseek-0123456789", 'synthetic"gate"typesafe-0123456789'
        token = "synthetic-gate-claude-token-0123456789"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            handoff = root / "handoff"
            handoff.write_text(f"DEEPSEEK_API_KEY={value}\nTYPESAFE_API_KEY={quoted}\n"
                               f"CLAUDE_CODE_ACCESS_TOKEN={token}\nZAI_API_KEY=short12\n")
            (root / "run/secrets/login/claude-code").mkdir(parents=True)
            (root / "artifacts").mkdir()
            output = root / "artifacts/readable-copies.json"
            check = ["python3", str(SCRIPT), "check-readable-copies", "--root", str(root / "run"),
                     "--root", str(root / "artifacts"), "--accept", str(root / "run/secrets/login"),
                     "--output", str(output)]
            clean = {name: item for name, item in os.environ.items()
                     if not name.startswith(("DEEPSEEK_", "ZAI_", "TYPESAFE_", "HARNESS_E2E_"))}
            environment = {**clean, "HARNESS_E2E_CREDENTIALS_FILE": str(handoff)}

            nothing = subprocess.run(check, env=environment, capture_output=True, text=True)
            self.assertEqual(nothing.returncode, 0, nothing.stdout + nothing.stderr)
            report = json.loads(output.read_text())
            self.assertEqual((report["found"], report["accepted"]), ([], []))
            self.assertGreater(report["scanned"]["processes"], 0)
            self.assertEqual(report["checked"], ["CLAUDE_CODE_ACCESS_TOKEN", "DEEPSEEK_API_KEY", "TYPESAFE_API_KEY"])
            self.assertEqual(report["too_short"], ["ZAI_API_KEY"])
            self.assertIn("::warning::ZAI_API_KEY is shorter", nothing.stderr)

            (root / "run/secrets/login/claude-code/.credentials.json").write_text(json.dumps({"token": token}))
            (root / "run/secrets/login/claude-code/notes.txt").write_text(value)
            (root / "artifacts/log.json").write_text(json.dumps({"said": quoted}))
            holder = subprocess.Popen(["sleep", "30"], env={**clean, "PLANTED": value})
            # Not dumpable: its environment is closed to this user, its command line is not.
            argued = subprocess.Popen(["python3", "-c", "import ctypes, time; ctypes.CDLL(None).prctl(4, 0, 0, 0, 0); "
                                       "print(flush=True); time.sleep(30)", value], env=clean, stdout=subprocess.PIPE)
            argued.stdout.readline()
            self.addCleanup(holder.kill)
            self.addCleanup(argued.kill)
            found = subprocess.run(check, env=environment, capture_output=True, text=True)
            self.assertEqual(found.returncode, 1, found.stdout + found.stderr)
            report = json.loads(output.read_text())
            self.assertIn({"where": f"/proc/{holder.pid}/environ", "name": "DEEPSEEK_API_KEY"}, report["found"])
            self.assertIn({"where": f"/proc/{argued.pid}/cmdline", "name": "DEEPSEEK_API_KEY"}, report["found"])
            self.assertIn({"where": str(root / "artifacts/log.json"), "name": "TYPESAFE_API_KEY"}, report["found"])
            self.assertIn({"where": str(root / "run/secrets/login/claude-code/notes.txt"), "name": "DEEPSEEK_API_KEY"},
                          report["found"])
            self.assertEqual(report["accepted"], [{"where": str(root / "run/secrets/login/claude-code/.credentials.json"),
                                                   "name": "CLAUDE_CODE_ACCESS_TOKEN"}])
            self.assertIn(f"/proc/{holder.pid}/environ DEEPSEEK_API_KEY", found.stderr)
            for said in (found.stdout, found.stderr, output.read_text()):
                self.assertNotIn("synthetic", said)
                self.assertNotIn("short12", said)
            # Read nothing, proved nothing: no process it could open fails it.
            with self.assertRaisesRegex(ValueError, "no process"):
                MODULE.readable_credential_copies({"DEEPSEEK_API_KEY": value}, [], [], proc=root / "artifacts")
            # The handoff gone means the values are unknown: never a pass.
            handoff.unlink()
            gone = subprocess.run(check, env=environment, capture_output=True, text=True)
            self.assertEqual(gone.returncode, 2, gone.stdout)

    def test_a_template_pin_never_holds_the_application_back(self):
        """The execution's lock wins, everything else runs latest. The Linkly
        fixture is checked out at one commit whose compose pinned harness to
        1.8.17; honouring it downgraded the application under test below the
        runner's control-plane contract."""
        contract = campaign_contract()
        contract["runtime"]["lock"] = lock_of({"state": "0.22.1"})
        template = {"containers": {
            "harness": {"worker": "package://harness", "version": "1.8.17"},
            "state": {"worker": "package://state", "version": "0.22.8"},
            "http": {"worker": "package://http", "version": "0.21.9"},
        }}
        project = MODULE.project_scaffold(contract, "project-one", Path("/data"), None, {}, template)
        versions = {name: container["version"] for name, container in project["containers"].items()}
        self.assertEqual(versions, {
            "harness": "latest", "state": "0.22.1", "http": "latest", "harness-e2e": "latest",
            "provider-deepseek": "latest",
        })

    def test_a_template_stack_adds_the_workers_the_template_does_not_declare(self):
        """The onboarding stack is the `harness` template plus the tour's
        worker. A stack container joins the project when the template has no
        worker of its package; when it does, the lock pins the version."""
        contract = campaign_contract()
        contract["runtime"]["lock"] = lock_of({"onboarding": "0.3.1", "harness": "1.8.60", "judge": "0.4.0"})
        contract["runtime"]["lock"]["graphs"] = {
            "onboarding": ["onboarding", "state"], "harness": ["harness", "judge", "state"], "fp": ["fp"],
        }
        # Assembled: the declared roots and what their graphs brought.
        contract["runtime"]["lock"]["graphs"]["harness-e2e"] = ["harness-e2e", "database"]
        contract["runtime"]["compose"] = {"containers": {
            "onboarding": {"worker": "package://onboarding", "version": "latest", "start_after": ["state", "judge"]},
            "harness": {"worker": "package://harness", "version": "latest"},
            "harness-e2e": {"worker": "package://harness-e2e", "version": "latest", "start_after": ["database"]},
            "fp": {"worker": "package://fp", "version": "latest"},
            "judge": {"worker": "package://judge", "version": "0.4.0"},
        }}
        template = {"containers": {
            "harness": {"worker": "package://harness", "version": "1.8.17"},
            "state": {"worker": "package://state", "version": "0.22.8"},
        }}
        project = MODULE.project_scaffold(contract, "project-one", Path("/data"), None, {}, template)
        versions = {name: container["version"] for name, container in project["containers"].items()}
        self.assertEqual(versions, {
            "harness": "1.8.60", "state": "latest", "onboarding": "0.3.1", "fp": "latest",
            "harness-e2e": "latest", "provider-deepseek": "latest",
        })
        # Ordered only after what the project declares; the runner comes in
        # as it always has, without the assembled order.
        self.assertEqual(project["containers"]["onboarding"]["start_after"], ["state"])
        self.assertNotIn("start_after", project["containers"]["harness-e2e"])
        self.assertEqual(set(template["containers"]), {"harness", "state"})

    def test_a_template_worker_runs_under_the_settings_the_stack_states_for_it(self):
        """The onboarding stack pins the IDE's scaffold templates
        (`code.templates.ref`) on the `harness` template's own `ide`: the
        template's settings stay, the stack's win key by key, and the lock
        still sets the version."""
        contract = campaign_contract()
        contract["runtime"]["lock"] = lock_of({"ide": "0.13.0", "harness": "1.9.1", "onboarding": "0.2.0"})
        contract["runtime"]["lock"]["graphs"] = {"ide": ["ide"], "harness": ["harness"], "onboarding": ["onboarding"]}
        contract["runtime"]["compose"] = {"containers": {
            "ide": {"worker": "package://ide", "version": "latest",
                    "config_override": {"code": {"templates": {"url": "https://example.test/templates.git",
                                                              "ref": "feat/candidate"}}},
                    "environment": {"III_TELEMETRY_ENABLED": "false"}},
            "harness": {"worker": "package://harness", "version": "1.9.1",
                        "config_override": {"max_children": 3}},
            "onboarding": {"worker": "package://onboarding", "version": "0.2.0",
                           "config_override": {"tour": {"steps": 10}}},
        }}
        template = {"containers": {
            "ide": {"worker": "package://ide", "version": "latest",
                    "config_override": {"code": {"templates": {"url": "https://github.com/iii-hq/templates.git",
                                                              "ref": "main", "cache": True},
                                                 "editor": "code"}},
                    "environment": {"IDE_LOG": "info"}},
            "harness": {"worker": "package://harness", "version": "1.8.17",
                        "config_override": {"max_children": 8, "max_depth": 4}},
        }}
        project = MODULE.project_scaffold(contract, "project-one", Path("/data"), None, {}, template)
        containers = project["containers"]
        self.assertEqual(containers["ide"]["config_override"], {"code": {
            "templates": {"url": "https://example.test/templates.git", "ref": "feat/candidate", "cache": True},
            "editor": "code",
        }})
        self.assertEqual(containers["ide"]["environment"], {"IDE_LOG": "info", "III_TELEMETRY_ENABLED": "false"})
        self.assertEqual(containers["harness"]["config_override"], {"max_children": 3, "max_depth": 4})
        self.assertEqual({name: containers[name]["version"] for name in ("ide", "harness", "onboarding")},
                         {"ide": "0.13.0", "harness": "1.9.1", "onboarding": "0.2.0"})
        # A worker the template does not declare joins with all it states.
        self.assertEqual(containers["onboarding"]["config_override"], {"tour": {"steps": 10}})
        # The template the groups share is not edited.
        self.assertEqual(template["containers"]["ide"]["config_override"]["code"]["templates"]["ref"], "main")

    def test_campaign_provider_is_added_to_templates_and_receives_its_pin_and_credentials(self):
        template = {"containers": {
            "subject": {"worker": "package://harness"},
            "provider-openai": {"worker": "package://provider-openai"},
        }}
        for provider in ("deepseek", "zai", "anthropic"):
            with self.subTest(provider=provider):
                contract = campaign_contract()
                contract["suite"]["subject"]["provider"] = provider
                contract["runtime"]["lock"] = lock_of({f"provider-{provider}": "1.2.3"})
                with tempfile.TemporaryDirectory() as directory:
                    private = Path(directory) / "all.env"
                    key = MODULE.credential_catalog()[0][provider]
                    private.write_text(f"{key}=synthetic-provider-0123456789\nOPENAI_API_KEY=synthetic-openai-0123456789\n")
                    project = MODULE.project_scaffold(
                        contract, "project-one", Path("/data"), str(private), {}, template,
                    )
                    container = project["containers"].get(f"provider-{provider}")
                # Its key reaches it through the router, never its environment.
                self.assertEqual(container, {
                    "worker": f"package://provider-{provider}",
                    "version": "1.2.3",
                    "environment": {"III_TELEMETRY_ENABLED": "false"},
                })
                self.assertNotIn("fp", project["containers"])
                self.assertNotIn("harness", project["containers"])
                self.assertEqual(set(template["containers"]), {"subject", "provider-openai"})

    def test_existing_provider_instances_are_preserved_without_duplicates(self):
        template = {"containers": {
            "harness": {"worker": "package://harness"},
            "selected-model": {
                "worker": "package://provider-deepseek", "config_name": "custom",
                "config_override": {"setting": "keep"},
            },
        }}
        with tempfile.TemporaryDirectory() as directory:
            private = Path(directory) / "all.env"
            private.write_text("DEEPSEEK_API_KEY=synthetic-deepseek-0123456789\n")
            project = MODULE.project_scaffold(
                campaign_contract(), "project-one", Path("/data"), str(private), {}, template,
            )
            providers = {name: container for name, container in project["containers"].items()
                         if container["worker"] == "package://provider-deepseek"}
            self.assertEqual(list(providers), ["selected-model"])
            self.assertEqual(providers["selected-model"]["config_override"], {"setting": "keep"})
            self.assertNotIn("env_file", providers["selected-model"])

    def test_campaign_provider_name_cannot_replace_an_unrelated_template_container(self):
        template = {"containers": {
            "harness": {"worker": "package://harness"},
            "provider-deepseek": {"worker": "path://./link"},
        }}
        with self.assertRaisesRegex(ValueError, "provider-deepseek"):
            MODULE.project_scaffold(campaign_contract(), "project-one", Path("/data"), None, {}, template)

    def test_every_container_keeps_iii_telemetry_off_whatever_the_daemon_inherited(self):
        template = {"containers": {
            "harness": {"worker": "package://harness"},
            "link": {"worker": "path://./link", "environment": {"III_TELEMETRY_ENABLED": "true"}},
        }}
        for scaffold in (
            MODULE.project_scaffold(campaign_contract(), "project-one", Path("/data"), None,
                                    {"harness.III_TELEMETRY_ENABLED": "true"}),
            MODULE.project_scaffold(campaign_contract(), "project-one", Path("/data"), None, {}, template,
                                    profile_root=Path("/isolated/project")),
        ):
            for name, container in scaffold["containers"].items():
                self.assertEqual(container["environment"]["III_TELEMETRY_ENABLED"], "false", name)

    def test_a_confined_subject_shell_is_the_ide_package_started_through_the_wrapper(self):
        """Only ide gets a start script: the command, quoted for the shell
        Compose runs it in, then its own package folder, which Compose names.
        A session then starts in a folder that shell reads, unless the stack
        names another, whether the harness is a package or built from a commit."""
        contract = campaign_contract()
        stack = contract["runtime"]["compose"] = {"containers": {
            name: {"worker": f"package://{name}", "version": "1.0.0"} for name in ("harness", "harness-e2e", "ide")}}
        command = ["python3", "/check out/scripts/confine_subject.py", "--deny", "/run root"]

        def scaffold(confinement=command):
            return MODULE.project_scaffold(contract, "project-one", Path("/data"), None, {},
                                           subject_confinement=confinement, subject_home="/run root/home")["containers"]

        self.assertEqual(
            {name: container["scripts"] for name, container in scaffold().items() if "scripts" in container},
            {"ide": {"run": "exec python3 '/check out/scripts/confine_subject.py' --deny '/run root' "
                            '--allow "$III_PACKAGE_DIR" -- "$III_PACKAGE_DIR/ide"'}})
        self.assertEqual(scaffold()["harness"]["config_override"]["default_filesystem_root"], "/run root/home")
        unconfined = scaffold(None)
        self.assertFalse(any("scripts" in container for container in unconfined.values()))
        self.assertNotIn("default_filesystem_root", unconfined["harness"].get("config_override", {}))
        stack["containers"]["harness"]["config_override"] = {"default_filesystem_root": "off"}
        self.assertEqual(scaffold()["harness"]["config_override"]["default_filesystem_root"], "off")
        stack["containers"]["harness"] = {"worker": "path:///builds/harness-0123abc", "scripts": {"run": "./run"}}
        contract["runtime"]["commits"] = {"harness": {"worker": "harness", "commit": "0123abc" * 5}}
        self.assertEqual(scaffold()["harness"]["config_override"]["default_filesystem_root"], "/run root/home")
        # Never a shell left unconfined while the group believes it confined: not
        # one the stack built beside the package, nor one with a start of its own.
        stack["containers"]["built"] = {"worker": "path:///builds/ide-0123abc", "scripts": {"run": "./run"}}
        contract["runtime"]["commits"]["built"] = {"worker": "ide", "commit": "0123abc" * 5}
        with self.assertRaisesRegex(ValueError, "container built has a start script of its own"):
            scaffold()
        del stack["containers"]["built"]
        stack["containers"]["ide"]["scripts"] = {"run": "./ide --own"}
        with self.assertRaisesRegex(ValueError, "container ide has a start script of its own"):
            scaffold()
        del stack["containers"]["ide"]
        with self.assertRaisesRegex(ValueError, "needs the stack's ide package"):
            scaffold()

    def test_base_projects_also_add_the_campaign_provider_when_it_is_not_declared(self):
        contract = campaign_contract()
        contract["suite"]["subject"]["provider"] = "anthropic"
        with tempfile.TemporaryDirectory() as directory:
            empty = Path(directory) / "all.env"
            empty.write_text("")
            project = MODULE.project_scaffold(contract, "project-one", Path("/data"), str(empty), {})
        # No credential received, none to scope: the provider starts without one.
        self.assertEqual(project["containers"].get("provider-anthropic"), {
            "worker": "package://provider-anthropic", "version": "latest",
            "environment": {"III_TELEMETRY_ENABLED": "false"},
        })

    def test_visual_worker_groups_include_canvas_only_for_their_shards(self):
        contract = campaign_contract()
        visual = {"execution_kind": "harness_turn", "runs": 1, "technical_retries": 0}
        contract["suite"]["groups"].extend([
            {"id": "case-form-flow-build", "scenarios": ["form_flow_build"], **visual},
            {"id": "case-state-machine-canvas-build", "scenarios": ["state_machine_canvas_build"], **visual},
        ])
        # The stack the execution assembles once carries Canvas for the suite,
        # at the whiteboard release the two tests are built on: not `latest`.
        shared = MODULE.project_scaffold(contract, "project-one", Path("/data"), None, {})
        self.assertEqual(shared["containers"]["canvas"], {"worker": "package://canvas", "version": "0.2.6",
                                                          "environment": {"III_TELEMETRY_ENABLED": "false"}})
        self.assertEqual(shared["containers"]["ade"]["version"], "latest")
        # A template project is scaffolded before any lock exists: Canvas is
        # the whiteboard there too, and what the execution locked afterwards.
        template = {"containers": {"harness": {"worker": "package://harness", "version": "1.8.17"}}}
        templated = MODULE.project_scaffold(contract, "project-one", Path("/data"), None, {}, template)
        self.assertEqual(templated["containers"]["canvas"]["version"], "0.2.6")
        self.assertEqual(templated["containers"]["harness"]["version"], "latest")
        contract["runtime"]["lock"] = lock_of({"harness": "1.9.3", "canvas": "0.2.5"})
        templated = MODULE.project_scaffold(contract, "project-one", Path("/data"), None, {}, template)
        self.assertEqual(templated["containers"]["canvas"]["version"], "0.2.5")
        del contract["runtime"]["lock"]
        # A Canvas the template declares is not the executor's: as any other
        # template worker it runs the newest release until a lock names one.
        template["containers"]["canvas"] = {"worker": "package://canvas", "version": "1.0.0"}
        own = MODULE.project_scaffold(contract, "project-one", Path("/data"), None, {}, template)
        self.assertEqual(own["containers"]["canvas"]["version"], "latest")
        ordinary = MODULE.project_scaffold(
            contract, "project-one", Path("/data"), None, {}, group_id="daily-core",
        )
        self.assertNotIn("canvas", ordinary["containers"])
        for group_id in ("case-form-flow-build", "case-state-machine-canvas-build"):
            visual = MODULE.project_scaffold(
                contract, "project-one", Path("/data"), None, {}, group_id=group_id,
            )
            self.assertEqual(visual["containers"]["canvas"]["worker"], "package://canvas")
        with self.assertRaisesRegex(ValueError, "unknown campaign group"):
            MODULE.project_scaffold(
                contract, "project-one", Path("/data"), None, {}, group_id="unknown",
            )

        # Assembled and locked: a group that builds no visual worker leaves
        # Canvas out again, with what only Canvas brought in, and its lock
        # names exactly what it declares.
        lock = lock_of({"harness": "1.9.3", "state": "0.22.8", "canvas": "0.4.0", "canvas-store": "0.1.0",
                        "ade": "1.16.3"})
        lock["graphs"] = {"harness": ["harness", "state"], "canvas": ["canvas", "canvas-store", "state"],
                          "ade": ["ade", "state"]}
        contract["runtime"].update(lock=lock, compose={"containers": {
            name: {"worker": f"package://{name}", "version": "latest"} for name in lock["containers"]
        }})
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "contract.json").write_text(json.dumps(contract))
            for group_id, expected in (("daily-core", ["harness", "state"]),
                                       ("case-form-flow-build", ["harness", "state", "canvas", "canvas-store", "ade"])):
                output = root / group_id / "worker-compose.yaml"
                output.parent.mkdir()
                result = subprocess.run(
                    ["python3", str(SCRIPT), "project", "--contract", str(root / "contract.json"),
                     "--group-id", group_id, "--namespace", "project-one", "--data-dir", "/data",
                     "--output", str(output)],
                    capture_output=True, text=True,
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                declared = yaml.safe_load(output.read_text())["containers"]
                written = yaml.safe_load((output.parent / "worker-compose.lock").read_text())
                with self.subTest(group=group_id):
                    self.assertEqual(sorted(set(declared) - {"harness-e2e", "provider-deepseek"}), sorted(expected))
                    self.assertEqual(sorted(written["containers"]), sorted(expected))
                    self.assertEqual(sorted(written["graphs"]), sorted({"harness", "canvas", "ade"} & set(expected)))

        template = {"containers": {"harness": {"worker": "package://harness"}}}
        pinned = MODULE.project_scaffold(
            contract, "project-one", Path("/data"), None, {}, template, group_id="case-form-flow-build",
        )
        self.assertEqual(pinned["containers"]["canvas"]["version"], "0.4.0")

    def test_console_page_groups_include_ade_only_for_their_shards(self):
        """The Harness is headless: the Console joins only the groups whose
        test drives a page injected into it."""
        contract = campaign_contract()
        build = {"execution_kind": "harness_turn", "runs": 1, "technical_retries": 0}
        contract["suite"]["groups"].extend([
            {"id": "case-chess-engine-build", "scenarios": ["chess_engine_build"], **build},
            {"id": "case-form-flow-build", "scenarios": ["form_flow_build"], **build},
        ])

        def workers(group_id=None):
            return set(MODULE.project_scaffold(
                contract, "project-one", Path("/data"), None, {}, group_id=group_id,
            )["containers"])

        self.assertLessEqual({"ade", "canvas"}, workers())
        self.assertFalse({"ade", "canvas"} & workers("daily-core"))
        self.assertEqual({"ade", "canvas"} & workers("case-chess-engine-build"), {"ade"})
        self.assertEqual({"ade", "canvas"} & workers("case-form-flow-build"), {"ade", "canvas"})

        # A template that declares the Console under its alias already has it.
        template = {"containers": {"harness": {"worker": "package://harness"},
                                   "console": {"worker": "package://console"}}}
        project = MODULE.project_scaffold(
            contract, "project-one", Path("/data"), None, {}, template,
            template_packages={"console": "ade"}, group_id="case-chess-engine-build",
        )["containers"]
        self.assertNotIn("ade", project)
        self.assertEqual(project["console"]["worker"], "package://ade")

        # Assembled and locked: each group keeps what its test needs and drops
        # what only the other worker brought in.
        lock = lock_of({"harness": "1.23.6", "state": "0.24.0", "canvas": "0.4.0", "canvas-store": "0.1.0",
                        "ade": "1.16.3", "ide": "0.13.17"})
        lock["graphs"] = {"harness": ["harness", "state"], "canvas": ["canvas", "canvas-store", "state"],
                          "ade": ["ade", "ide", "state"]}
        contract["runtime"].update(lock=lock, compose={"containers": {
            name: {"worker": f"package://{name}", "version": "latest"} for name in lock["containers"]
        }})
        brought = {"ade", "ide", "canvas", "canvas-store"}
        self.assertFalse(brought & workers("daily-core"))
        self.assertEqual(brought & workers("case-chess-engine-build"), {"ade", "ide"})
        self.assertEqual(brought & workers("case-form-flow-build"), brought)

        # One the stack declares stays in every group; only what preparation
        # added is left out.
        contract["runtime"]["test_workers"] = ["canvas"]
        self.assertEqual(brought & workers("daily-core"), {"ade", "ide"})
        contract["runtime"]["test_workers"] = ["ade", "canvas"]
        self.assertFalse(brought & workers("daily-core"))

        # On a template, what preparation added joins its tests' groups alone,
        # and a declared one runs in the template's container, whatever its name.
        def templated(group_id, *names):
            return MODULE.project_scaffold(
                contract, "project-one", Path("/data"), None, {},
                {"containers": {name: {"worker": f"package://{name}"} for name in ("harness", *names)}},
                template_packages={"console": "ade"}, group_id=group_id,
            )["containers"]

        self.assertNotIn("ade", templated("daily-core"))
        self.assertEqual(templated("case-chess-engine-build")["ade"]["version"], "1.16.3")
        contract["runtime"]["test_workers"] = ["canvas"]
        self.assertIn("ade", templated("daily-core"))
        aliased = templated("daily-core", "console")
        self.assertNotIn("ade", aliased)
        self.assertEqual(aliased["console"]["worker"], "package://ade")
        contract["runtime"]["test_workers"] = ["ade", "canvas"]

        # A Harness that still brings the Console keeps it in every group.
        lock["graphs"]["harness"] = ["harness", "state", "ade", "ide"]
        self.assertEqual(brought & workers("daily-core"), {"ade", "ide"})

    def test_an_agent_profile_on_the_default_stack_leaves_provider_and_directory_to_the_graph(self):
        """Harness depends on the Directory and on several providers, pinned in
        its graph. Declaring either again while assembling is a second spec
        Compose refuses ("conflicting sources, versions, or settings"); the
        groups then configure the Directory the graph brought."""
        contract = campaign_contract()
        contract["suite"]["agent_profile"] = "ade-worker-builder"
        contract["suite"]["subject"]["provider"] = "anthropic"
        assembled = MODULE.project_scaffold(
            contract, "e2e-prepare", Path("/data"), None, {},
            profile_root=Path("/project"), assembling=True,
        )
        self.assertEqual(sorted(assembled["containers"]),
                         sorted(declared_base()["containers"]))
        # The same contract in a group, without the lock yet: both are ensured.
        group = MODULE.project_scaffold(
            contract, "e2e-group", Path("/data"), None, {}, profile_root=Path("/project"),
        )
        self.assertIn("iii-directory", group["containers"])
        self.assertIn("provider-anthropic", group["containers"])
        # Frozen, the group configures the Directory the graph brought (see the
        # assembled-stack test); a lock with none cannot gain one.
        contract["runtime"]["lock"] = lock_of({"harness": "1.8.31"})
        contract["runtime"]["compose"] = {"containers": {"harness": {"worker": "package://harness"}}}
        with self.assertRaisesRegex(ValueError, "brings no iii-directory"):
            MODULE.project_scaffold(
                contract, "e2e-group", Path("/data"), None, {}, profile_root=Path("/project"), group_id="daily-core",
            )

    def test_a_group_starts_the_assembled_stack_exactly_and_keeps_its_lock_beside_it(self):
        """Compose checks the lock against every package container's worker and
        selector, so the group stamps what is per group and nothing else."""
        assembled = {"namespace": "e2e-prepare", "containers": {
            "harness": {"worker": "package://harness", "version": "latest"},
            # Named with the registry host: still the runner, the provider and
            # the Directory, never a second declaration of them.
            "e2e": {"worker": "package://api.workers.iii.dev/harness-e2e", "version": "0.12.3",
                    "config_name": "e2e-prepare-harness-e2e", "config_override": {"data_dir": "/prepare"}},
            "provider-deepseek": {"worker": "package://api.workers.iii.dev/provider-deepseek", "version": "latest"},
            "directory": {"worker": "package://api.workers.iii.dev/iii-directory", "version": "0.3.1"},
            "state": {"worker": "package://state", "version": "0.22.8", "env_file": ["/prepare/.env"]},
            "llm-router": {"worker": "package://llm-router"},
            "db": {"worker": "package://api.workers.iii.dev/database", "version": "0.5.20"},
        }}
        contract = campaign_contract()
        contract["runtime"].update(compose=assembled, lock=lock_of({"harness": "1.9.3", "state": "0.22.8"}))
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "contract.json").write_text(json.dumps(contract))
            (root / ".env").write_text("")  # the group received no credential
            output = root / "stack/worker-compose.yaml"
            output.parent.mkdir()
            result = subprocess.run(
                ["python3", str(SCRIPT), "project", "--contract", str(root / "contract.json"),
                 "--namespace", "e2e-group", "--data-dir", str(root / "native"),
                 "--env-file", str(root / ".env"), "--output", str(output),
                 "--profile-root", str(root / "project"),
                 "--environment", "harness-e2e.HARNESS_E2E_LANE=local-pr"],
                capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            project = yaml.safe_load(output.read_text())
            self.assertEqual(yaml.safe_load((output.parent / "worker-compose.lock").read_text()),
                             contract["runtime"]["lock"])
        self.assertEqual(project["namespace"], "e2e-group")
        self.assertEqual(
            {name: (c["worker"], c.get("version")) for name, c in project["containers"].items()},
            {name: (c["worker"], c.get("version")) for name, c in assembled["containers"].items()},
        )
        runner = project["containers"]["e2e"]
        self.assertEqual(runner["config_name"], "e2e-group-harness-e2e")
        self.assertEqual(runner["config_override"]["data_dir"], str(root / "native"))
        # The runner names what it measured by the lock the group starts, not
        # by the checkout it was built from.
        self.assertEqual(json.loads(runner["environment"].pop("HARNESS_E2E_STACK_VERSIONS")),
                         {"harness": "1.9.3", "state": "0.22.8"})
        self.assertEqual(runner["environment"], {
            "HARNESS_E2E_LANE": "local-pr", "III_TELEMETRY_ENABLED": "false", "HARNESS_E2E_STACK_MODE": "registry",
            "HARNESS_E2E_STACK_DIGEST": MODULE.canonical_sha256(contract["runtime"]["lock"])})
        self.assertEqual(project["containers"]["directory"]["config_override"]["agents_folder"],
                         str(root / "project/agents"))
        # iii 0.24.3+ serves the package's empty default as the live value:
        # the runner's `primary` database is declared, not left to the worker.
        self.assertEqual(project["containers"]["db"]["config_override"],
                         {"databases": {"primary": {"url": "sqlite:./data/iii.db"}}})
        # No container names an env file, the runner included.
        self.assertEqual({name: c["env_file"] for name, c in project["containers"].items() if "env_file" in c}, {})

    def test_a_template_database_keeps_its_databases_and_gains_primary(self):
        template = {"containers": {
            "harness": {"worker": "package://harness"},
            "database": {"worker": "package://database", "config_override": {
                "databases": {"app": {"url": "sqlite:./app.db"}, "primary": {"url": "sqlite:./mine.db"}},
            }},
            "other-db": {"worker": "package://database"},
        }}
        project = MODULE.project_scaffold(campaign_contract(), "project-one", Path("/data"), None, {}, template)
        self.assertEqual(project["containers"]["database"]["config_override"]["databases"],
                         {"app": {"url": "sqlite:./app.db"}, "primary": {"url": "sqlite:./mine.db"}})
        self.assertEqual(project["containers"]["other-db"]["config_override"]["databases"],
                         {"primary": {"url": "sqlite:./data/iii.db"}})

    def test_only_a_template_that_ships_agents_or_skills_brings_profile_assets(self):
        """linkly-agentic ships neither: its Directory keeps downloading the
        skills of every worker the subject adds."""
        source = RUNNER_SCRIPT.read_text()
        start = source.index('if [[ -n "$project_template" ]]; then\n  failure_phase=template_scaffold')
        block = source[start:source.index("# Every credential the group received", start)]
        shell = '''set -Eeuo pipefail
repo_root=$1 run_root=$1 artifact_dir=$1 project_dir=$1/project contract_path=$1/contract.json
project_template=linkly-agentic iii_bin=scaffold profile_assets=false
fail() { printf '%s\\n' "$1" >&2; return 1; }
git() { echo abc; }
scaffold() { mkdir -p "$4"; for folder in $SHIPPED; do mkdir -p "$4/$folder"; done; }
'''
        for shipped, expected in (("", "false"), ("agents", "true"), ("skills", "true")):
            with self.subTest(shipped=shipped), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                (root / "logs").mkdir()
                (root / "stack").mkdir()
                (root / "contract.json").write_text(json.dumps({"runtime": {"template": {"revision": "abc"}}}))
                result = subprocess.run(["bash", "-c", shell + block + 'echo "$profile_assets"', "runner", str(root)],
                    env={**os.environ, "SHIPPED": shipped}, capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), expected)

    def test_pinned_downloads_preserve_template_profiles_and_fail_on_real_errors(self):
        source = RUNNER_SCRIPT.read_text()
        function = source[source.index("load_profile_assets() {"):source.index("wait_for_profiles() {")]
        start = source.index('if [[ "$profile_assets" == true ]]', source.index('failure_phase=project_start'))
        block = source[start:source.index("# The suite's profile and the profiles its generated tests", start)]
        for mode in ("ok", "missing", "broken", "misplaced"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                (root / "project/agents").mkdir(parents=True)
                (root / "template-assets/agents").mkdir(parents=True)
                (root / "template-assets/agents/tech-lead.md").write_text("selected template")
                (root / "contract.json").write_text("{}")
                # The declaration names the workers whose skills are pinned.
                (root / "artifacts/stack").mkdir(parents=True)
                (root / "artifacts/stack/declared-workers.json").write_text(
                    json.dumps([{"worker": "harness", "version": "1.2.3"}])
                )
                shell = '''set -Eeuo pipefail
run_root=$1
artifact_dir=$1/artifacts
project_dir=$1/project
contract_path=$1/contract.json
compose_file=$1/worker-compose.yaml
contract_tool="$2"
profile_assets=true
iii_failed=$1/iii-failed
fail() { printf '%s\\n' "$1" >&2; return 1; }
project_trigger() {
  test "$1" = directory::skills::download_from_registry
  test "$(jq -r '.version' <<<"$2")" = 1.2.3
  # As iii_trigger names a call that failed.
  if [[ "$MODE" == missing || "$MODE" == broken ]]; then printf '%s' "$1" >"$iii_failed"; fi
  if [[ "$MODE" == missing ]]; then echo 'D310 not_found: registry worker "harness" has no published skills bundle.' >&2; return 1; fi
  if [[ "$MODE" == broken ]]; then echo 'registry unavailable' >&2; return 1; fi
  printf 'downloaded profile' >"$project_dir/agents/tech-lead.md"
  root="$project_dir/.iii/registry-skills"
  [[ "$MODE" == misplaced ]] && root="$project_dir/skills"
  mkdir -p "$root/harness"
  printf '# Harness\\n' >"$root/harness/SKILL.md"
  printf '{"namespace":"harness","skills_written":["SKILL.md"],"source":{"version":"1.2.3"}}\\n'
}
'''
                result = subprocess.run(["bash", "-c", shell + function + block, "runner", str(root), str(SCRIPT)],
                    env={**os.environ, "MODE": mode}, capture_output=True, text=True)
                if mode in ("broken", "misplaced"):
                    self.assertNotEqual(result.returncode, 0)
                    if mode == "broken":
                        self.assertIn("Could not load pinned skills", result.stderr)
                        # The failure that ends the group stays named.
                        self.assertTrue((root / "iii-failed").exists())
                    else:
                        self.assertIn("was not written below the frozen skill root", result.stderr)
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual((root / "project/agents/tech-lead.md").read_text(), "selected template")
                    if mode == "ok":
                        self.assertTrue((root / "project/.iii/registry-skills/harness/SKILL.md").is_file())
                    # A worker with no skills bundle is no cause of a later failure.
                    self.assertFalse((root / "iii-failed").exists())

    def test_agent_profile_is_validated_and_reaches_native_admission(self):
        contract = campaign_contract()
        original = MODULE.materialize_request(contract, catalog(), group_id="daily-core")
        contract["suite"]["agent_profile"] = "console-ui"
        MODULE.validate_suite(contract["suite"])
        request = MODULE.materialize_request(contract, catalog(), group_id="daily-core")
        self.assertEqual(request["agent"], "console-ui")
        self.assertNotEqual(request["idempotency_key"], original["idempotency_key"])
        self.assertNotIn("agent_profile", request)
        for invalid in [" ", {"id": "reviewer", "content": "body"}]:
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                MODULE.validate_suite({**contract["suite"], "agent_profile": invalid})

    def test_runner_waits_for_an_existing_profile_and_fails_if_it_stays_missing(self):
        source = RUNNER_SCRIPT.read_text()
        function_start = source.index("wait_for_profiles() {")
        function = source[function_start:source.index("# `compose::add`", function_start)]
        group_start = source.index("# Group stack is now up")
        block = source[source.index("# The suite's profile and the profiles its generated tests", group_start):
                       source.index("failure_phase=runner_readiness", group_start)]
        for available_after in [0, 1, 99]:
            with self.subTest(available_after=available_after), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                (root / "stack").mkdir()
                (root / "contract.json").write_text(json.dumps({"suite": {"agent_profile": "console-ui"}}))
                shell = '''set -Eeuo pipefail
artifact_dir=$1
contract_path=$1/contract.json
attempts=0
sleep() { SECONDS=$((SECONDS + 60)); }
fail() { printf '%s\\n' "$1" >&2; return 1; }
project_trigger() {
  jq -cn --arg function "$1" --argjson payload "$2" '{function:$function,payload:$payload}' >>"$artifact_dir/calls.jsonl"
  attempts=$((attempts + 1))
  if ((attempts <= AVAILABLE_AFTER)); then return 1; fi
  printf '{"id":"console-ui"}\\n'
}
'''
                result = subprocess.run(["bash", "-c", shell + function + block, "runner", str(root), str(SCRIPT)],
                                        env={**os.environ, "AVAILABLE_AFTER": str(available_after)},
                                        capture_output=True, text=True)
                calls = [json.loads(line) for line in (root / "calls.jsonl").read_text().splitlines()]
                self.assertTrue(all(call == {"function": "directory::agents::get", "payload": {"id": "console-ui"}} for call in calls))
                self.assertEqual(len(calls), min(available_after + 1, 3))
                if available_after == 99:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("Directory profile console-ui has unresolved inheritance", result.stderr)
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(json.loads((root / "stack/profiles/console-ui.json").read_text()),
                                     {"id": "console-ui"})

    def test_common_runner_contains_only_the_compose_path(self):
        runner = RUNNER_SCRIPT.read_text()
        self.assertIn("compose::add", runner)
        self.assertIn("compose::up", runner)
        self.assertIn("compose::status", runner)
        self.assertIn("compose::down", runner)
        self.assertNotIn("iii " + "worker", runner)
        self.assertNotIn("iii-" + "worker", runner)
        self.assertNotIn("iii." + "lock", runner)

    def test_common_runner_keeps_the_one_env_file_private_and_out_of_the_evidence(self):
        runner = RUNNER_SCRIPT.read_text()
        # Outside the project, under a folder ide's protected globs refuse
        # (**/secrets/**) to coder::* and shell::fs::*.
        self.assertIn('env_file="$run_root/secrets/all.env"', runner)
        self.assertIn('--root "$run_root/secrets/login"', runner)
        self.assertIn('chmod 700 "$compose_state" "${env_file%/*}"', runner)
        self.assertIn('chmod 600 "$env_file"', runner)
        self.assertIn(': >"$project_dir/.env"', runner)
        # Neither the engine nor the compose daemon keeps a credential, or
        # where the launcher's are, to lend to every worker.
        self.assertEqual(runner.count('exec env "${scrub[@]}"'), 2)
        self.assertIn("scrub=(-u HARNESS_E2E_CREDENTIALS_FILE)", runner)
        self.assertLess(runner.index("credential_names=$(cut"), runner.index("scrub=("))
        # The runtime tree is checked before any credential is written into it.
        self.assertLess(runner.index("validate-layout"), runner.index(': >"$env_file"'))
        # And written after a template scaffold, so it replaces the placeholder.
        self.assertLess(runner.index("project init"), runner.index(': >"$env_file"'))
        self.assertNotIn("$artifact_dir/.env", runner)
        # The runner learns their names, to redact their values in what it writes.
        self.assertLess(runner.index("credentials-env"), runner.index("harness-e2e.HARNESS_E2E_CREDENTIALS=$credential_names"))

    def test_a_subscription_token_the_stack_withholds_writes_no_login(self):
        for provider, variable in (("openai-codex", "CODEX_ACCESS_TOKEN"), ("claude-code", "CLAUDE_CODE_ACCESS_TOKEN")):
            contract = campaign_contract()
            contract["suite"]["subject"]["provider"] = provider
            contract["runtime"]["withheld_credentials"] = [variable]
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory) / "login"
                self.assertIsNone(MODULE.subscription_login(contract, {variable: "synthetic-token"}, root, 0))
                self.assertFalse(root.exists())

    def test_a_subscription_provider_signs_in_with_the_access_token_alone(self):
        now = 1_800_000_000
        token = "eyJhbGciOiJub25lIn0." + base64.urlsafe_b64encode(json.dumps(
            {"exp": now + 864_000, MODULE.CODEX_AUTH_CLAIM: {"chatgpt_account_id": "acct-claim"}}
        ).encode()).decode().rstrip("=") + ".signature"
        contract = campaign_contract()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "login"
            contract["suite"]["subject"]["provider"] = "openai-codex"
            assignment, evidence = MODULE.subscription_login(contract, {"CODEX_ACCESS_TOKEN": token}, root, now)
            folder = root / "openai-codex"
            self.assertEqual(assignment, f"provider-openai-codex.CODEX_HOME={folder}")
            self.assertEqual(json.loads((folder / "auth.json").read_text()),
                             {"auth_mode": "chatgpt", "tokens": {"access_token": token, "account_id": "acct-claim"}})
            self.assertEqual((folder / "auth.json").stat().st_mode & 0o777, 0o600)
            self.assertEqual(folder.stat().st_mode & 0o777, 0o700)
            self.assertEqual(evidence, {"provider": "openai-codex", "source": "env",
                                        "expires_at": "2027-01-25T08:00:00+00:00"})
            # The account the token was pasted with wins over its claim.
            MODULE.subscription_login(contract, {"CODEX_ACCESS_TOKEN": token, "CODEX_ACCOUNT_ID": "acct-1"}, root, now)
            self.assertEqual(json.loads((folder / "auth.json").read_text())["tokens"]["account_id"], "acct-1")

            contract["suite"]["subject"]["provider"] = "claude-code"
            environ = {"CLAUDE_CODE_ACCESS_TOKEN": "sk-ant-oat01-access", "CLAUDE_CODE_EXPIRES_AT": str((now + 3600) * 1000)}
            # An hour is less than the group may run: said, and it still runs.
            with unittest.mock.patch("sys.stderr", new_callable=io.StringIO) as said:
                assignment, evidence = MODULE.subscription_login(contract, environ, root, now)
            self.assertEqual(said.getvalue(),
                             "[WARN] CLAUDE_CODE_ACCESS_TOKEN expires at 2027-01-15T09:00:00+00:00, before the group's "
                             "deadline; provider-claude-code may be signed out before the group ends\n")
            with unittest.mock.patch("sys.stderr", new_callable=io.StringIO) as said:
                MODULE.subscription_login(contract, {**environ, "HARNESS_E2E_RUN_TIMEOUT_SECONDS": "600"}, root, now)
            self.assertEqual(said.getvalue(), "")
            folder = root / "claude-code"
            self.assertEqual(assignment, f"provider-claude-code.CLAUDE_CONFIG_DIR={folder}")
            self.assertEqual(json.loads((folder / ".credentials.json").read_text()),
                             {"claudeAiOauth": {"accessToken": "sk-ant-oat01-access", "expiresAt": (now + 3600) * 1000}})
            self.assertEqual((folder / ".credentials.json").stat().st_mode & 0o777, 0o600)
            self.assertNotIn("sk-ant", json.dumps(evidence))

            # A provider that takes a key has no login; a subscription one
            # without its token starts signed out, said out loud.
            contract["suite"]["subject"]["provider"] = "deepseek"
            self.assertIsNone(MODULE.subscription_login(contract, {}, root, now))
            # On GitHub the group job's secrets reach the credentials file by
            # the catalog's names: the access token alone is a credential,
            # its account no secret, and nothing else a login holds.
            self.assertEqual(
                MODULE.catalog_credentials({"CODEX_ACCESS_TOKEN": token, "CODEX_ACCOUNT_ID": "acct-1",
                                            "CODEX_REFRESH_TOKEN": "never", "CODEX_ID_TOKEN": "never"}),
                {"CODEX_ACCESS_TOKEN": token})
            contract["suite"]["subject"]["provider"] = "claude-code"
            with unittest.mock.patch("sys.stderr", new_callable=io.StringIO) as said:
                self.assertIsNone(MODULE.subscription_login(contract, {"CODEX_ACCESS_TOKEN": token}, root, now))
            self.assertEqual(said.getvalue(),
                             "[WARN] CLAUDE_CODE_ACCESS_TOKEN is not set; provider-claude-code starts without a credential\n")

    def test_the_launcher_fails_a_dead_login_and_keeps_every_token_out_of_the_evidence(self):
        runner = RUNNER_SCRIPT.read_text()
        env_block = ': >"$env_file"' + runner.split(': >"$env_file"', 1)[1].split("\n\n", 1)[0] + "\n"
        marker = "# A subscription provider (openai-codex"
        login_block = marker + runner.split(marker, 1)[1].split("\nfi\n", 1)[0] + "\nfi\n"
        shell = """set -Eeuo pipefail
contract_tool=$1 contract_path=$2 run_root=$3 artifact_dir=$4 env_file=$3/.env
assemble_only=""
project_args=()
failure_phase=earlier
log() { printf '%s\\n' "$*" >&2; }
fail() { printf '[FAIL] %s\\n' "$1" >&2; return 1; }
trap 'printf "phase=%s\\n" "$failure_phase"' EXIT
""" + env_block + login_block + 'printf "%s\\n" "${project_args[@]}"\n'

        def launch(directory: Path, provider: str, env: dict[str, str], handed: dict[str, str]):
            contract = campaign_contract()
            contract["suite"]["subject"]["provider"] = provider
            (directory / "contract.json").write_text(json.dumps(contract))
            (directory / "run").mkdir()
            (directory / "artifacts/stack").mkdir(parents=True)
            # The launcher runs without them: they come from its handoff file.
            handoff = directory / "handoff"
            MODULE.write_private(handoff, handed)
            clean = {name: value for name, value in os.environ.items()
                     if not name.startswith(("CODEX_", "CLAUDE_CODE_", "DEEPSEEK_", "ZAI_", "TYPESAFE_"))}
            return subprocess.run(
                ["bash", "-c", shell, "launcher", str(SCRIPT), str(directory / "contract.json"),
                 str(directory / "run"), str(directory / "artifacts")],
                env={**clean, **env, "HARNESS_E2E_CREDENTIALS_FILE": str(handoff)},
                capture_output=True, text=True, check=False,
            )

        expired = "eyJhbGciOiJub25lIn0." + base64.urlsafe_b64encode(
            json.dumps({"exp": 1_000}).encode()).decode().rstrip("=") + ".signature"
        with tempfile.TemporaryDirectory() as directory:
            result = launch(Path(directory), "openai-codex", {}, {"CODEX_ACCESS_TOKEN": expired})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("[FAIL] CODEX_ACCESS_TOKEN expired before the group started", result.stderr)
            self.assertTrue(result.stdout.endswith("phase=credentials\n"), result.stdout)
            self.assertFalse((Path(directory) / "run/secrets/login").exists())

        with tempfile.TemporaryDirectory() as directory:
            expires_at = str(int((time.time() + 7200) * 1000))
            result = launch(Path(directory), "claude-code", {
                # As run_in_image.sh names the --env-file's variables; the
                # expiry, no secret, comes by name.
                "HARNESS_E2E_CREDENTIALS": "CLAUDE_CODE_ACCESS_TOKEN ZAI_API_KEY",
                "CLAUDE_CODE_EXPIRES_AT": expires_at,
            }, {
                "CLAUDE_CODE_ACCESS_TOKEN": "sk-ant-oat01-group-access",
                "ZAI_API_KEY": "zai-key", "DEEPSEEK_API_KEY": "deepseek-key",
            })
            self.assertEqual(result.returncode, 0, result.stderr)
            login = Path(directory) / "run/secrets/login/claude-code"
            self.assertEqual(result.stdout.splitlines(),
                             ["--environment", f"provider-claude-code.CLAUDE_CONFIG_DIR={login}", "phase=earlier"])
            self.assertEqual(json.loads((login / ".credentials.json").read_text())["claudeAiOauth"]["accessToken"],
                             "sk-ant-oat01-group-access")
            # The stack's env file carries it, as every credential the group
            # received, for the runner to redact by value.
            self.assertEqual((Path(directory) / "run/.env").read_text(),
                             "CLAUDE_CODE_ACCESS_TOKEN=sk-ant-oat01-group-access\n"
                             "DEEPSEEK_API_KEY=deepseek-key\nZAI_API_KEY=zai-key\n")
            evidence = Path(directory) / "artifacts/stack/credentials.json"
            self.assertEqual(json.loads(evidence.read_text())["source"], "env")
            for path in (Path(directory) / "artifacts").rglob("*"):
                if path.is_file():
                    self.assertNotIn("group-access", path.read_text())

    def test_the_launcher_runs_without_credentials_in_its_environment(self):
        """Any process of the subject's user reads the launcher's environment:
        the launcher hands itself what the group received in a private file
        and runs again without it, or any catalog name it was given."""
        runner = RUNNER_SCRIPT.read_text()
        marker = "# A process's environment is readable"
        head = marker + runner.split(marker, 1)[1].split("' EXIT\n", 1)[0] + "' EXIT\n"
        self.assertLess(runner.index(marker), runner.index("run_root=$(mktemp -d"))
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            probe = root / "probe.sh"
            probe.write_text('printf "%s %s %s %s\\n" "${DEEPSEEK_API_KEY:+set}" "${ANTHROPIC_API_KEY:+set}" '
                             '"${CUSTOM_TOKEN:+set}" "$HARNESS_E2E_CREDENTIALS_FILE"\n')
            shell = f"set -Eeuo pipefail\ncontract_tool={SCRIPT}\nlauncher={probe}\n" + head
            clean = {name: value for name, value in os.environ.items()
                     if not name.startswith(("DEEPSEEK_", "ZAI_", "TYPESAFE_", "ANTHROPIC_", "HARNESS_E2E_"))}
            result = subprocess.run(["bash", "-c", shell], capture_output=True, text=True, env={
                **clean, "TMPDIR": directory, "HARNESS_E2E_CREDENTIALS": "ZAI_API_KEY CUSTOM_TOKEN",
                # Received, but no env file can carry it: never handed off, still dropped.
                "CUSTOM_TOKEN": "synthetic-custom\n0123456789",
                "DEEPSEEK_API_KEY": "synthetic-deepseek-0123456789", "ZAI_API_KEY": "synthetic-zai-0123456789",
                # Not received, still a catalog name: dropped all the same.
                "ANTHROPIC_API_KEY": "synthetic-anthropic-0123456789",
            })
            self.assertEqual(result.returncode, 0, result.stderr)
            dropped_deepseek, dropped_anthropic, dropped_custom, handoff = result.stdout.split(" ")
            self.assertEqual((dropped_deepseek, dropped_anthropic, dropped_custom), ("", "", ""))
            handoff = Path(handoff.strip())
            self.assertEqual(handoff.parent, root)
            self.assertEqual(handoff.stat().st_mode & 0o777, 0o600)
            self.assertEqual(MODULE.read_env_file(handoff), {
                "DEEPSEEK_API_KEY": "synthetic-deepseek-0123456789", "ZAI_API_KEY": "synthetic-zai-0123456789"})
            self.assertNotIn("synthetic", result.stdout + result.stderr)
            # Run again with the file, it does not hand off twice, and no early
            # exit leaves the file behind.
            again = subprocess.run(["bash", "-c", shell + "exit 2\n"], capture_output=True, text=True,
                                   env={**clean, "HARNESS_E2E_CREDENTIALS_FILE": str(handoff)})
            self.assertEqual((again.returncode, again.stdout), (2, ""))
            self.assertFalse(handoff.exists())

    def test_keys_reach_the_vault_and_leave_every_file_before_the_subject_exists(self):
        runner = RUNNER_SCRIPT.read_text()
        up = runner.rindex('capture_processes "$artifact_dir/stack/processes-during.json"')
        imported = runner.index("secrets::import")
        staged = runner.index('rm -f -- "$env_file"')
        checked = runner.index("check-readable-copies")
        handed = runner.rindex('rm -f -- "$HARNESS_E2E_CREDENTIALS_FILE"')
        run = runner.index("project_trigger e2e::run")
        self.assertLess(up, imported)
        self.assertLess(imported, staged)
        self.assertLess(staged, checked)
        self.assertLess(runner.index("failure_phase=materialization"), checked)
        self.assertLess(checked, handed)
        self.assertLess(handed, run)
        self.assertIn('--root "$run_root" --root "$artifact_dir"', runner)
        # Every exit removes the handoff, after the retry that still needs it.
        cleanup = runner[runner.index("cleanup() {"):runner.index("\n}\n", runner.index("cleanup() {"))]
        self.assertLess(cleanup.index('bash "$launcher"'), cleanup.index('rm -f -- "${HARNESS_E2E_CREDENTIALS_FILE:-}"'))
        self.assertLess(cleanup.index('rm -f -- "${HARNESS_E2E_CREDENTIALS_FILE:-}"'), cleanup.index('exit "$status"'))

    def test_the_launcher_waits_until_each_consumer_resolved_its_own_secret(self):
        """The router takes its key at once, the judge on its next call, and
        the subject's provider through the router, whose catalog then fills:
        the runs wait for all of it, and say which consumer had no key."""
        source = RUNNER_SCRIPT.read_text()
        start = source.index("vault_ready() {")
        functions = source[start:source.index("\n}\n", source.index("await_vault() {")) + 3]
        shell = """set -Eeuo pipefail
root=$1 contract_path=$1/contract.json repo_root=$2 probe_ms=5000 vault_wait_seconds=$3 iii_failed=$1/failed
fail() { printf '[FAIL] %s\\n' "$1" >&2; return 1; }
# One canned answer per call, the last one kept.
project_trigger() {
  local file="$root/answers/$1"
  printf '%s\\n' "$1" >>"$root/calls"
  head -n 1 "$file"
  if (($(wc -l <"$file") > 1)); then sed -i 1d "$file"; fi
}
""" + functions + 'await_vault "$(cat "$root/grants")"\n'
        missing = "secret DEEPSEEK_API_KEY not found in the secrets worker; store it there or fix the reference"
        answers = {
            "router::provider::list": [
                {"providers": [{"id": "deepseek", "configured": False, "credential_source": "secret",
                                "credential_error": missing}]},
                {"providers": [{"id": "deepseek", "configured": True, "credential_source": "secret"},
                               {"id": "zai", "configured": False, "credential_source": "none"}]},
            ],
            "judge-typesafe::status": [{"configured": True}],
            "secrets::list": [
                {"secrets": [
                    {"name": "DEEPSEEK_API_KEY", "consumers": ["llm-router"], "updated_at": "2026-11-20T10:00:00.100Z",
                     "last_resolved_at": "2026-11-20T10:00:00.107Z", "last_resolved_by": "llm-router"},
                    {"name": "TYPESAFE_API_KEY", "consumers": ["judge-typesafe"], "updated_at": "2026-11-20T10:00:00.200Z",
                     "last_resolved_at": None, "last_resolved_by": None}]},
                {"secrets": [
                    {"name": "DEEPSEEK_API_KEY", "consumers": ["llm-router"], "updated_at": "2026-11-20T10:00:00.100Z",
                     "last_resolved_at": "2026-11-20T10:00:00.107Z", "last_resolved_by": "llm-router"},
                    {"name": "TYPESAFE_API_KEY", "consumers": ["judge-typesafe"], "updated_at": "2026-11-20T10:00:00.200Z",
                     "last_resolved_at": "2026-11-20T10:00:01.000Z", "last_resolved_by": "judge-typesafe"}]},
            ],
            "router::models::list": [{"models": []}, {"models": [{"id": "deepseek-chat"}]}],
        }

        def wait(answered: dict, seconds: int):
            directory = Path(tempfile.mkdtemp())
            self.addCleanup(lambda: subprocess.run(["rm", "-rf", str(directory)]))
            (directory / "answers").mkdir()
            for function, lines in answered.items():
                (directory / "answers" / function).write_text("".join(json.dumps(line) + "\n" for line in lines))
            (directory / "contract.json").write_text(json.dumps(campaign_contract()))
            (directory / "grants").write_text(
                '{"name":"DEEPSEEK_API_KEY","source":"dotenv","consumers":["llm-router"]}\n'
                '{"name":"TYPESAFE_API_KEY","source":"dotenv","consumers":["judge-typesafe"]}')
            result = subprocess.run(["bash", "-c", shell, "launcher", str(directory), str(ROOT), str(seconds)],
                                    capture_output=True, text=True)
            return result, (directory / "calls").read_text().splitlines()

        result, calls = wait(answers, 60)
        self.assertEqual(result.returncode, 0, result.stderr)
        # The judge resolves on the status call, so the vault is read after it.
        self.assertLess(calls.index("judge-typesafe::status"), calls.index("secrets::list"))
        self.assertEqual(calls.count("router::models::list"), 2)

        result, _ = wait({**answers, "router::provider::list": answers["router::provider::list"][:1]}, 1)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(missing, result.stderr)

    def test_common_runner_keeps_grading_files_outside_the_subject_project(self):
        runner = RUNNER_SCRIPT.read_text()
        self.assertIn('evaluation_dir="$run_root/evaluation"', runner)
        self.assertIn('harness-e2e.HARNESS_E2E_RUN_DIR=$evaluation_dir', runner)
        self.assertNotIn('harness-e2e.HARNESS_E2E_RUN_DIR=$project_dir', runner)

    def test_runtime_layout_requires_canonical_disjoint_roots(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            allowed = root / "target"
            artifacts = allowed / "evidence"
            runtime = root / "runtime"
            artifacts.mkdir(parents=True)
            runtime.mkdir()
            MODULE.validate_runtime_layout(artifacts, runtime, allowed)
            for overlapping in [artifacts, artifacts / "runtime", allowed]:
                overlapping.mkdir(exist_ok=True)
                with self.assertRaisesRegex(ValueError, "must not overlap"):
                    MODULE.validate_runtime_layout(artifacts, overlapping, allowed)
            link = root / "runtime-link"
            link.symlink_to(artifacts, target_is_directory=True)
            with self.assertRaisesRegex(ValueError, "must not overlap"):
                MODULE.validate_runtime_layout(artifacts, link, allowed)
            outside = root / "outside"
            outside.mkdir()
            with self.assertRaisesRegex(ValueError, "canonical target directory"):
                MODULE.validate_runtime_layout(allowed / ".." / "outside", runtime, allowed)

    def test_common_runner_rejects_uploaded_tmpdir_before_writing_credentials(self):
        (ROOT / "target").mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="artifact-layout-test-", dir=ROOT / "target") as directory:
            artifacts = Path(directory)
            contract_file = artifacts.parent / f"{artifacts.name}-contract.json"
            contract_file.write_text(json.dumps(campaign_contract()))
            self.addCleanup(contract_file.unlink)
            result = subprocess.run(
                ["bash", str(RUNNER_SCRIPT)],
                env={
                    **os.environ,
                    "HARNESS_E2E_ARTIFACTS_DIR": str(artifacts),
                    "HARNESS_E2E_CONTRACT": str(contract_file),
                    "HARNESS_E2E_CAMPAIGN_GROUP_ID": "daily-core",
                    "TMPDIR": str(artifacts),
                    "DEEPSEEK_API_KEY": "fake-secret-never-upload",
                    "ZAI_API_KEY": "fake-secret-never-upload",
                },
                capture_output=True,
                text=True,
                timeout=15,
                check=False,
            )
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertIn("must not overlap", result.stdout)
            self.assertFalse(list(artifacts.rglob("*.env")))
            self.assertFalse(list(artifacts.glob("harness-e2e-compose.*")))
            self.assertFalse(list(artifacts.glob("harness-e2e-handoff.*")))

    def test_uploads_preserve_hidden_files_only_from_validated_packages_or_safe_diagnostics(self):
        workflow = WORKFLOW.read_text()
        for kind in ["group", "root"]:
            step = workflow.split(f"- name: Upload {kind} observation bundle", 1)[1].split("\n      - name:", 1)[0]
            self.assertIn("include-hidden-files: true", step)
            self.assertIn(f"steps.{kind}_package.outcome == 'success'", step)
            self.assertIn(f"steps.{kind}_package_failure.outcome == 'success'", step)
            self.assertIn(f"steps.{kind}_package_failure.outputs.path", step)

    def test_packaging_failure_diagnostic_never_copies_the_unvalidated_tree(self):
        workflow = WORKFLOW.read_text()
        for kind in ["group", "root"]:
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                unvalidated = root / "unvalidated"
                unvalidated.mkdir()
                (unvalidated / ".env").write_text("API_KEY=fake-secret-never-upload\n")
                step = workflow.split(f"- name: Preserve safe {kind} packaging diagnostic", 1)[1].split("\n      - name:", 1)[0]
                self.assertIn(f"steps.{kind}_package.outcome == 'failure'", step)
                script = textwrap.dedent(step.split("run: |\n", 1)[1])
                github_output = root / "github-output"
                subprocess.run(
                    ["bash", "-c", script],
                    cwd=unvalidated,
                    env={**os.environ, "RUNNER_TEMP": str(root), "GITHUB_OUTPUT": str(github_output)},
                    check=True,
                    capture_output=True,
                    text=True,
                )
                diagnostic = Path(github_output.read_text().strip().removeprefix("path="))
                self.assertFalse(diagnostic.is_relative_to(unvalidated))
                self.assertEqual([path.name for path in diagnostic.iterdir()], ["failure.json"])
                failure = json.loads((diagnostic / "failure.json").read_text())
                self.assertEqual(failure["phase"], "artifact_packaging")
                self.assertEqual(failure["outcome"], "infra_failed")
                self.assertNotIn("fake-secret-never-upload", json.dumps(failure))

    def test_common_runner_preserves_native_data_and_awaits_compose_add(self):
        runner = RUNNER_SCRIPT.read_text()
        self.assertIn('e2e_data="$artifact_dir/native"', runner)
        self.assertIn("await_compose_add", runner)
        self.assertIn("compose::operation", runner)
        self.assertNotIn('e2e_data="$run_root/e2e-data"', runner)

    def test_common_runner_waits_for_the_runner_function_after_compose_starts(self):
        runner = RUNNER_SCRIPT.read_text()
        self.assertIn("failure_phase=runner_readiness", runner)
        self.assertIn("E2E runner did not register e2e::scenarios-list", runner)
        self.assertLess(
            runner.index("failure_phase=runner_readiness"),
            runner.index("failure_phase=materialization"),
        )

    def test_common_runner_reports_terminal_failure_and_keeps_partial_results(self):
        runner = RUNNER_SCRIPT.read_text()
        results_block = runner.split("terminal_phase=$(", 1)[1].split(
            "\nfailure_phase=compose_down", 1
        )[0]
        results_block = "terminal_phase=$(" + results_block
        shell = """set -Eeuo pipefail
artifact_dir=$1
e2e_data="$artifact_dir/native"
repo_root=$2
remote_execution_id=execution-1
iii_failed=$1/iii-failed
project_trigger() {
  if [[ "$1" == "e2e::results-get" ]]; then
    printf '%s\n' "$RESULTS_RESPONSE"
  else
    return 1
  fi
}
fail() {
  printf '[FAIL] %s\n' "$1" >&2
  return 1
}
""" + results_block

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            artifacts = root / "artifacts"
            native = artifacts / "native/execution-1"
            native.mkdir(parents=True)
            (artifacts / "logs").mkdir()
            (artifacts / "status.json").write_text(
                json.dumps(
                    {
                        "execution_id": "execution-1",
                        "phase": "failed",
                        "terminal": True,
                        "error": "shell preflight failed",
                    }
                )
            )
            journal = native / "journal/events/00000001.json"
            journal.parent.mkdir(parents=True)
            journal.write_text('{"event":"RunFailed"}\n')

            fake_repo = root / "repo/scripts"
            fake_repo.mkdir(parents=True)
            (fake_repo / "extract_kanban_reports.py").write_text(
                "import pathlib, sys\n"
                "pathlib.Path(sys.argv[sys.argv.index('--output-dir') + 1]).mkdir(parents=True, exist_ok=True)\n"
                "print('{}')\n"
            )

            for invalid_path in (None, 7, {}):
                with self.subTest(result_path=invalid_path):
                    missing = subprocess.run(
                        ["bash", "-c", shell, "runner", str(artifacts), str(fake_repo.parent)],
                        env={
                            **os.environ,
                            "RESULTS_RESPONSE": json.dumps(
                                {
                                    "execution_id": "execution-1",
                                    "phase": "failed",
                                    "result_path": invalid_path,
                                    "observation": {"outcome": {"error": "shell preflight failed"}},
                                }
                            ),
                        },
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertNotEqual(missing.returncode, 0)
                    self.assertIn("[FAIL] shell preflight failed", missing.stderr)
            self.assertTrue(journal.is_file())

            payloads = {
                "results.json": b'{"result":"partial"}\n',
                "manifest.json": b'{"manifest":"partial"}\n',
                "observation.json": b'{"outcome":{"error":"shell preflight failed"}}\n',
            }
            for name, payload in payloads.items():
                (native / name).write_bytes(payload)
            partial_response = {
                "execution_id": "execution-1",
                "phase": "failed",
                "result_path": "execution-1/results.json",
                "observation": {
                    "evidence": {
                        "results_sha256": f"sha256:{hashlib.sha256(payloads['results.json']).hexdigest()}",
                        "manifest_sha256": f"sha256:{hashlib.sha256(payloads['manifest.json']).hexdigest()}",
                    }
                },
            }
            partial = subprocess.run(
                ["bash", "-c", shell, "runner", str(artifacts), str(fake_repo.parent)],
                env={**os.environ, "RESULTS_RESPONSE": json.dumps(partial_response)},
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(partial.returncode, 0)
            self.assertIn("[FAIL] shell preflight failed", partial.stderr)
            for name, payload in payloads.items():
                self.assertEqual((artifacts / name).read_bytes(), payload)

            (artifacts / "status.json").write_text(json.dumps({"phase": "completed"}))
            completed = subprocess.run(
                ["bash", "-c", shell, "runner", str(artifacts), str(fake_repo.parent)],
                env={**os.environ, "RESULTS_RESPONSE": json.dumps(partial_response)},
                capture_output=True,
                text=True,
            )
            self.assertEqual(completed.returncode, 0, completed.stderr)

    def test_finalizer_uploads_root_evidence_even_after_aggregate_failure(self):
        workflow = WORKFLOW.read_text()
        root_upload = workflow.split("- name: Upload root observation bundle", 1)[1]
        self.assertIn("if: always()", root_upload.split("- name:", 1)[0])
        self.assertIn("group observation artifact was not available",
                      (WORKFLOW.parents[2] / "scripts/executor.sh").read_text())

    def test_a_field_this_version_does_not_know_is_carried_not_rejected(self):
        value = campaign_contract()
        value["suite"]["groups"][0]["timeout_minutes"] = 45
        value["reporting"] = {"channel": "#releases"}
        MODULE.validate_contract(value)

    def test_cli_companions_are_archives_of_the_release_with_digests(self):
        value = campaign_contract()
        companion = {"asset": "iii-init-x86_64-unknown-linux-musl.tar.gz", "sha256": "sha256:" + "a" * 64}
        value["runtime"]["cli"]["companions"] = [companion]
        MODULE.validate_contract(value)
        for broken, error in (({"asset": "../iii.tar.gz"}, "must name an archive"),
                              ({"sha256": "a" * 12}, "sha256")):
            value["runtime"]["cli"]["companions"] = [{**companion, **broken}]
            with self.subTest(broken=broken), self.assertRaisesRegex(ValueError, error):
                MODULE.validate_contract(value)

    def test_rejects_a_suite_the_pinned_runner_cannot_execute(self):
        contract = campaign_contract()
        contract["suite"]["groups"][0]["scenarios"] = ["a_scenario_that_never_shipped"]
        with self.assertRaisesRegex(ValueError, "has no scenario a_scenario_that_never_shipped"):
            MODULE.materialize_request(contract, catalog(), group_id="daily-core")

    def test_materializes_one_observe_only_group(self):
        contract = campaign_contract()
        request = MODULE.materialize_request(contract, catalog(), group_id="daily-core")
        self.assertEqual(request["scenarios"], ["direct_answer"])
        self.assertEqual(request["model"], "deepseek-v4-flash")
        self.assertEqual(request["run_contract"]["mode"]["decision"], "observe_only")
        self.assertEqual(
            set(request["run_contract"]["plan"]),
            {"id", "revision", "sha256", "catalog_sha256"},
        )
        # The plan the runner records is this contract, and the catalog digest
        # it verifies is the one its own scenarios-list reported.
        self.assertEqual(
            request["run_contract"]["plan"]["sha256"], MODULE.canonical_sha256(contract)
        )
        self.assertEqual(
            request["run_contract"]["plan"]["catalog_sha256"], catalog()["catalog_sha256"]
        )
        self.assertEqual(request["idempotency_key"], MODULE.observation_idempotency_key(request))

    def test_generated_tests_travel_to_the_run_request_and_its_key(self):
        contract = campaign_contract()
        spec = {"id": "prefix-change", "prompt": "Change the tool set, then continue."}
        plain = MODULE.materialize_request(contract, catalog(), group_id="daily-core")
        self.assertNotIn("specs", plain)
        contract["suite"]["specs"] = [spec]
        MODULE.validate_suite(contract["suite"])
        request = MODULE.materialize_request(contract, catalog(), group_id="daily-core")
        self.assertEqual(request["specs"], [spec])
        # Another set of generated tests is another execution.
        self.assertNotEqual(request["idempotency_key"], plain["idempotency_key"])
        self.assertEqual(request["idempotency_key"], MODULE.observation_idempotency_key(request))
        for bad in ([], [spec] * 5, ["not an object"]):
            contract["suite"]["specs"] = bad
            with self.assertRaisesRegex(ValueError, "suite.specs"):
                MODULE.validate_suite(contract["suite"])

    def test_suite_materializes_the_manifest_the_aggregator_consumes(self):
        manifest = MODULE.campaign_manifest(campaign_contract())
        self.assertEqual(manifest["kind"], "harness-e2e-campaign")
        self.assertEqual(manifest["campaign_id"], "daily")
        self.assertEqual(manifest["lane"], "daily")
        self.assertEqual([group["id"] for group in manifest["groups"]], ["daily-core"])
        # Every case counts the same: no weight and no profile travel.
        self.assertEqual(
            sorted(manifest),
            ["campaign_id", "failure_policy", "groups", "kind", "lane"],
        )
        self.assertEqual(
            sorted(manifest["groups"][0]),
            ["execution_kind", "id", "runs", "scenarios", "technical_retries"],
        )
        self.assertEqual(manifest["groups"][0]["scenarios"], ["direct_answer"])

    def test_preserves_catalog_owned_canonical_seed(self):
        changed = catalog()
        canonical_seed = 0x746F6F6C00000001
        changed["scenarios"][0]["seed"] = canonical_seed
        changed["scenarios"][0]["case_id"] = "direct_answer:v2:seed-746f6f6c00000001"
        request = MODULE.materialize_request(campaign_contract(), changed, group_id="daily-core")
        self.assertEqual(request["seed"], 4404)
        self.assertEqual(request["run_contract"]["selected_cases"][0]["seed"], canonical_seed)

    def test_rejects_invalid_catalog_seed(self):
        changed = catalog()
        changed["scenarios"][0]["seed"] = -1
        with self.assertRaisesRegex(ValueError, "non-negative integer"):
            MODULE.materialize_request(campaign_contract(), changed, group_id="daily-core")

    def test_scaffold_carries_project_roots_and_execution_config(self):
        contract = campaign_contract()
        with tempfile.TemporaryDirectory() as directory:
            data_dir = Path(directory).resolve() / "runs"
            scaffold = MODULE.project_scaffold(contract, "project-one", data_dir, {}, {})
        declared = declared_base()["containers"]
        self.assertEqual(set(scaffold["containers"]), set(declared))
        for worker, container in declared.items():
            scaffolded = scaffold["containers"][worker]
            self.assertEqual(scaffolded["worker"], f"package://{worker}")
            self.assertEqual(scaffolded["version"], container.get("version", "latest"))
        runner = scaffold["containers"]["harness-e2e"]
        self.assertEqual(runner["config_name"], "project-one-harness-e2e")
        self.assertEqual(
            runner["config_override"],
            {
                "data_dir": str(data_dir),
                "control_database": "primary",
                "control_namespace": "project-one",
            },
        )
        self.assertNotIn("config_override", scaffold["containers"]["harness"])
        self.assertNotIn("config_name", scaffold["containers"]["harness"])

    def test_scaffold_provisions_only_requested_harness_limits(self):
        with tempfile.TemporaryDirectory() as directory:
            contract = campaign_contract()
            contract["suite"]["groups"][0]["scenarios"] = ["spawn_depth_cap"]
            scaffold = MODULE.project_scaffold(
                contract, "project-one", Path(directory).resolve() / "runs", {}, {}
            )
            harness = scaffold["containers"]["harness"]
            self.assertEqual(harness["config_override"], {"max_depth": 1})
            self.assertEqual(harness["config_name"], "project-one-harness")

    def pinned_contract(self):
        """A contract whose stack built harness from a commit: the path://
        worker preparation declared, and one dependency held beside it."""
        contract = campaign_contract()
        built = "/checkout/target/harness-e2e-contract/workers/app"
        contract["runtime"]["compose"] = {"containers": {
            "app": {"worker": f"path://{built}", "scripts": {"run": f"exec {built}/bin/harness"},
                    "working_dir": ".", "config_override": {"max_depth": 3, "mode": "loop"},
                    "start_after": ["llm-router"]},
            "llm-router": {"worker": "package://llm-router", "version": "1.4.27"},
            "harness-e2e": {"worker": "package://harness-e2e", "version": "0.15.1"},
        }}
        contract["runtime"]["lock"] = lock_of({"llm-router": "1.4.27", "harness-e2e": "0.15.1"})
        contract["runtime"]["commits"] = {"app": {
            "worker": "harness", "repository": "iii-hq/workers", "path": "harness",
            "commit": "3f2a9c1" + "d" * 33, "dependencies": ["llm-router"],
            "config": {"max_depth": 3, "mode": "loop"}, "env": {"RUST_LOG": "info"}}}
        return contract, built

    def test_a_worker_built_from_a_commit_is_still_the_package_it_was_built_from(self):
        contract, built = self.pinned_contract()
        contract["suite"]["groups"][0]["scenarios"] = ["spawn_depth_cap"]
        project = MODULE.project_scaffold(contract, "project-one", Path("/data"), None, {})
        app = project["containers"]["app"]
        self.assertEqual(app["worker"], f"path://{built}")
        # Harness's limits reach it over its own default config.
        self.assertEqual(app["config_override"], {"max_depth": 1, "mode": "loop"})
        self.assertEqual(app["config_name"], "project-one-harness")
        self.assertNotIn("harness", project["containers"])

    def test_assembly_before_the_lock_names_no_stack_yet(self):
        """`prepare assemble` scaffolds before the stack is locked: a worker
        built from a commit already reports `@<sha7>`, but there is no lock to
        digest, so the runner names nothing until the group starts it."""
        contract, _ = self.pinned_contract()
        del contract["runtime"]["lock"]
        project = MODULE.project_scaffold(contract, "e2e-prepare", Path("/data"), None, {}, assembling=True)
        runner = project["containers"]["harness-e2e"]
        self.assertFalse({"HARNESS_E2E_STACK_MODE", "HARNESS_E2E_STACK_VERSIONS", "HARNESS_E2E_STACK_DIGEST"}
                         & set(runner.get("environment") or {}))

    def test_a_template_runs_the_build_the_stack_pinned_with_its_held_dependencies(self):
        contract, built = self.pinned_contract()
        template = {"containers": {
            "subject": {"worker": "package://harness", "version": "1.8.17", "start_after": ["console"],
                        "config_name": "subject", "config_override": {"mode": "chat"},
                        "environment": {"RUST_LOG": "warn"}, "scripts": {"pre_run": "true"}},
            "router": {"worker": "package://llm-router", "version": "1.4.0"},
            "console": {"worker": "package://ade"},
        }}
        project = MODULE.project_scaffold(contract, "project-one", Path("/data"), None, {}, template)
        containers = project["containers"]
        # Only where it comes from and how it starts change; the template's
        # role keeps its own, over the build's defaults.
        self.assertEqual(containers["subject"], {
            "worker": f"path://{built}",
            "scripts": {"pre_run": "true", "run": f"exec {built}/bin/harness"},
            "working_dir": ".",
            "start_after": ["console"],
            "config_name": "subject",
            "config_override": {"max_depth": 3, "mode": "chat"},
            "environment": {"RUST_LOG": "warn", "III_TELEMETRY_ENABLED": "false"},
        })
        # The dependency the template declares runs what the execution locked.
        self.assertEqual(containers["router"]["version"], "1.4.27")
        self.assertNotIn("llm-router", containers)
        # Without it, the held dependency is declared as the stack declared it.
        template["containers"].pop("router")
        project = MODULE.project_scaffold(contract, "project-one", Path("/data"), None, {}, template)
        self.assertEqual(project["containers"]["llm-router"]["version"], "1.4.27")

    def test_a_held_database_gets_the_runners_database_merged_once(self):
        contract, _ = self.pinned_contract()
        contract["runtime"]["compose"]["containers"]["database"] = {
            "worker": "package://database", "version": "0.5.20",
            "config_override": {"databases": {"other": {"url": "sqlite:./other.db"}}}}
        contract["runtime"]["commits"]["app"]["dependencies"].append("database")
        project = MODULE.project_scaffold(contract, "project-one", Path("/data"), None, {})
        databases = [container for container in project["containers"].values()
                     if container["worker"] == "package://database"]
        self.assertEqual(len(databases), 1)
        self.assertEqual(databases[0]["config_override"]["databases"], {
            "other": {"url": "sqlite:./other.db"}, "primary": {"url": MODULE.DATABASE_PRIMARY_URL}})

    def test_the_run_names_a_worker_built_from_a_commit_by_its_commit(self):
        contract, _ = self.pinned_contract()
        contract["suite"]["groups"][0]["scenarios"] = ["direct_answer"]
        request = MODULE.materialize_request(
            contract, catalog(), group_id="daily-core",
            installed=MODULE.built_versions({"harness": "1.8.8-rc.3", "state": "0.22.17"}, contract),
        )
        target = request["run_contract"]["target"]
        self.assertEqual(target["version"], "@3f2a9c1")
        self.assertEqual(target["stack"]["stack_versions"], {"harness": "@3f2a9c1", "state": "0.22.17"})

    def test_compose_evidence_binds_the_declaration_yaml_namespace_and_lifecycle(self):
        contract = campaign_contract()
        expected = {"harness": "1.9.0", "harness-e2e": "0.6.0-experimental"}
        with tempfile.TemporaryDirectory() as directory:
            compose_path = Path(directory) / "worker-compose.yaml"
            compose_path.write_text(yaml.safe_dump({
                "namespace": "project-one",
                "containers": {
                    worker: {"worker": f"package://{worker}", "version": "latest"}
                    for worker in expected
                },
            }))
            declared = MODULE.declared_workers(compose_path)
            evidence = MODULE.compose_evidence(
                contract,
                compose_path,
                "project-one",
                {name: {"status": "ok"} for name in ("add", "up", "status", "down")},
                {
                    "workers": [
                        {"name": worker, "version": version, "namespace": "project-one"}
                        for worker, version in expected.items()
                    ]
                },
                {"before": [], "during": [], "after": []},
            )
        self.assertEqual(evidence["contract_sha256"], MODULE.canonical_sha256(contract))
        self.assertEqual(evidence["namespace"], "project-one")
        self.assertEqual(set(evidence["lifecycle"]), {"add", "up", "status", "down"})
        self.assertEqual(
            evidence["runtime"]["requested_roots"],
            declared,
        )
        self.assertEqual(evidence["runtime"]["observed_versions"]["harness"], "1.9.0")

    def test_compose_evidence_warns_about_a_container_the_engine_did_not_report(self):
        """The engine lists workers by container name; a template may run a
        package under another name (Linkly: `console` runs `ade`). Compose has
        already gated the start, so what it does not report is shown, and a
        finished run is never discarded over it."""
        contract = campaign_contract()
        workers = {"workers": [
            {"name": "console", "version": "1.9.35", "namespace": "project-one"},
            {"name": "harness", "version": "1.9.0", "namespace": "project-one"},
        ]}
        cases = (
            ({"console": {"worker": "package://ade"}, "harness": {"worker": "package://harness"}}, []),
            ({"fp": {"worker": "package://fp"}, "harness": {"worker": "package://harness"}},
             ["containers the engine did not report: fp"]),
        )
        for containers, warnings in cases:
            with self.subTest(containers=sorted(containers)), tempfile.TemporaryDirectory() as directory:
                compose_path = Path(directory) / "worker-compose.yaml"
                compose_path.write_text(yaml.safe_dump({"namespace": "project-one", "containers": containers}))
                evidence = MODULE.compose_evidence(
                    contract, compose_path, "project-one",
                    {name: {} for name in ("add", "up", "status", "down")},
                    workers, {"before": [], "during": [], "after": []},
                )
                self.assertEqual(evidence["runtime"]["version_report_warnings"], warnings)
                self.assertEqual(evidence["runtime"]["observed_versions"]["harness"], "1.9.0")

    def test_compose_evidence_rejects_the_lifecycle_executable_unless_iii_started_it(self):
        """Compose boots a VM worker through the helper; the executor running
        it is lifecycle outside Compose."""
        contract = campaign_contract()
        expected = {
            node["worker"]: node["version"]
            for node in contract["orchestration"]["nodes"]
            if node["kind"] == "binary"
        }
        helper = "iii-" + "worker"
        # As ps lists it: Compose's own title, cut to 15 characters in comm.
        compose = {"pid": 10, "ppid": 1, "comm": "iii:c:e2~732b2f",
                   "args": "iii:c:e2e-004bdf4d-onboarding-tour compose --namespace e2e-004bdf4d-onboarding-tour"}
        vm = {"pid": 11, "ppid": 10, "comm": helper, "args": f"/run/bin/{helper} __vm-boot"}
        with tempfile.TemporaryDirectory() as directory:
            compose_path = Path(directory) / "worker-compose.yaml"
            compose_path.write_text("namespace: project-one\ncontainers: {}\n")

            def evidence(during):
                return MODULE.compose_evidence(
                    contract,
                    compose_path,
                    "project-one",
                    {name: {} for name in ("add", "up", "status", "down")},
                    {"workers": [{"name": worker, "version": version} for worker, version in expected.items()]},
                    {"before": [], "during": during, "after": []},
                )

            evidence([compose, vm, {"pid": 12, "ppid": 11, "comm": helper, "args": helper}])
            evidence([{**compose, "comm": "iii", "args": "/run/bin/iii compose"}, vm])
            for during in ([{"comm": helper, "args": helper}],
                           [{"pid": 11, "ppid": 5, "comm": "bash", "args": f"{helper} start"}],
                           [compose, {**vm, "ppid": 1}]):
                with self.subTest(during=during), self.assertRaisesRegex(ValueError, "forbidden lifecycle executable"):
                    evidence(during)

    def test_packages_raw_file_digests(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "results.json").write_text("{}\n")
            manifest = MODULE.package_bundle(root, campaign_contract(), {"run_id": 7, "run_attempt": 1})
        self.assertEqual(manifest["terminal_payload"], "results.json")
        self.assertRegex(manifest["files"][0]["sha256"], r"^sha256:[0-9a-f]{64}$")

    def test_package_preserves_native_journal_without_terminal_results(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            event = root / "native/executions/run-1/journal/events/00000001.json"
            event.parent.mkdir(parents=True)
            event.write_text('{"event":"RunCommitted"}\n')
            manifest = MODULE.package_bundle(
                root, campaign_contract(), {"run_id": 7, "run_attempt": 1}
            )
        self.assertIsNone(manifest["terminal_payload"])
        self.assertIn(
            "native/executions/run-1/journal/events/00000001.json",
            [entry["path"] for entry in manifest["files"]],
        )

    def test_group_and_root_packages_preserve_hidden_checkpoint_bytes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            group = root / "groups" / "daily-core"
            checkpoint = group / "native/executions/.workflow-state/workflow-resume/state.json"
            checkpoint.parent.mkdir(parents=True)
            payload = b'{"state_sha256":"sha256:checkpoint","state":{"sequence":3}}\n'
            checkpoint.write_bytes(payload)
            for package_root in [group, root]:
                manifest = MODULE.package_bundle(package_root, campaign_contract(), {})
                reference = next(entry for entry in manifest["files"] if entry["path"].endswith("state.json"))
                self.assertEqual(reference["path"], checkpoint.relative_to(package_root).as_posix())
                self.assertEqual(reference["sha256"], f"sha256:{hashlib.sha256(payload).hexdigest()}")
                self.assertEqual(reference["size_bytes"], len(payload))
                self.assertEqual(checkpoint.read_bytes(), payload)

    def test_package_withholds_credential_paths_and_says_so_instead_of_dropping_the_group(self):
        for relative, held in [(".env", ".env"), (".env.local", ".env.local"), ("provider-zai.env", "provider-zai.env"),
                               ("secrets/key", "secrets"), ("stack/data/secrets/sentinel", "stack/data/secrets"),
                               (".aws/credentials", ".aws"), (".ssh/id_ed25519", ".ssh"), (".gnupg/key", ".gnupg")]:
            with self.subTest(relative=relative), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                credential = root / relative
                credential.parent.mkdir(parents=True, exist_ok=True)
                credential.write_text("fake-secret-never-upload\n")
                (root / "results.json").write_text("{}\n")
                manifest = MODULE.package_bundle(root, campaign_contract(), {})
                self.assertEqual(manifest["withheld"],
                                 [{"path": held, "withheld": "credential", "reason": "reserved credential path"}])
                self.assertFalse((root / held).exists())
                self.assertEqual([entry["path"] for entry in manifest["files"]], ["results.json"])
                self.assertEqual(manifest["terminal_payload"], "results.json")
                self.assertNotIn("fake-secret", json.dumps(manifest))

    def test_separate_runtime_secrets_are_not_part_of_the_artifact_manifest(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            artifacts = root / "target" / "evidence"
            artifacts.mkdir(parents=True)
            secrets = root / "runtime" / "secrets"
            secrets.mkdir(parents=True)
            (secrets / "provider-zai.env").write_text("ZAI_API_KEY=fake-secret-never-upload\n")
            (artifacts / "failure.json").write_text('{"outcome":"infra_failed"}\n')
            MODULE.validate_runtime_layout(artifacts, secrets.parent, root / "target")
            manifest = MODULE.package_bundle(artifacts, campaign_contract(), {})
            self.assertEqual([entry["path"] for entry in manifest["files"]], ["failure.json"])

    def test_a_group_forwards_exactly_the_credentials_it_received_into_the_stack(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            contract = campaign_contract()
            contract["suite"]["subject"]["provider"] = "anthropic"
            contract_path = root / "contract.json"
            contract_path.write_text(json.dumps(contract))
            env_file = root / ".env"
            environment = {
                "PATH": os.environ["PATH"],
                # What run_in_image.sh names from its --env-file.
                "HARNESS_E2E_CREDENTIALS": "OPENAI_API_KEY ANTHROPIC_API_KEY lower_case",
                "OPENAI_API_KEY": "sk-openai-0123456789",
                "ANTHROPIC_API_KEY": "",
                # Always taken from the environment when set.
                "DEEPSEEK_API_KEY": "sk-deepseek-0123456789",
                # Never a credential: not named, whatever it looks like.
                "GITHUB_TOKEN": "ghs_token_never_forwarded",
                "XAI_API_KEY": "sk-xai-not-received",
                "lower_case": "not-a-name",
            }
            result = subprocess.run(
                ["python3", str(SCRIPT), "credentials-env", "--contract", str(contract_path), "--output", str(env_file)],
                env=environment, capture_output=True, text=True, check=True,
            )
            self.assertEqual(env_file.read_text(),
                             "DEEPSEEK_API_KEY=sk-deepseek-0123456789\nOPENAI_API_KEY=sk-openai-0123456789\n")
            self.assertEqual(env_file.stat().st_mode & 0o777, 0o600)
            # The model's provider without its key: said, and the group runs.
            self.assertIn("[WARN] ANTHROPIC_API_KEY is not set; provider-anthropic starts without a credential",
                          result.stderr)
            self.assertNotIn("sk-", result.stdout + result.stderr)
            contract["suite"]["subject"]["provider"] = "openai"
            contract_path.write_text(json.dumps(contract))
            result = subprocess.run(
                ["python3", str(SCRIPT), "credentials-env", "--contract", str(contract_path), "--output", str(env_file)],
                env=environment, capture_output=True, text=True, check=True,
            )
            self.assertNotIn("[WARN]", result.stderr)
            # A key the stack withholds never reaches the vault or the router.
            contract["runtime"]["withheld_credentials"] = ["OPENAI_API_KEY"]
            contract_path.write_text(json.dumps(contract))
            result = subprocess.run(
                ["python3", str(SCRIPT), "credentials-env", "--contract", str(contract_path), "--output", str(env_file)],
                env=environment, capture_output=True, text=True, check=True,
            )
            self.assertEqual(env_file.read_text(), "DEEPSEEK_API_KEY=sk-deepseek-0123456789\n")
            self.assertIn("[WARN] OPENAI_API_KEY is withheld by the stack", result.stderr)
            for invalid in ("OPENAI_API_KEY", ["OPENAI_API_KEY"] * 2, ["not a name"]):
                contract["runtime"]["withheld_credentials"] = invalid
                with self.assertRaisesRegex(ValueError, "withheld_credentials"):
                    MODULE.withheld_credentials(contract)

    def test_github_forwards_only_the_catalogs_credentials_among_its_secrets(self):
        # The step's environment: the catalog's secrets it names, and
        # whatever else a runner sets.
        secrets = {
            "DEEPSEEK_API_KEY": "sk-deepseek-0123456789",
            "OPENAI_API_KEY": "sk-openai-0123456789",
            "ZAI_API_KEY": "",
            # Other secrets and variables: never forwarded, even one that
            # looks like a provider key.
            "CHOCOLATEY_API_KEY": "choco-never-forwarded",
            "III_CI_APP_PRIVATE_KEY": "-----BEGIN KEY-----\nnever\n-----END KEY-----",
            "NPM_TOKEN": "npm-never-forwarded",
            "GITHUB_TOKEN": "ghs-never-forwarded",
        }
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "provider-credentials.env"
            output.write_text("STALE=never\n")
            output.chmod(0o644)
            result = subprocess.run(
                ["python3", str(SCRIPT), "credentials-file", "--output", str(output)],
                env={"PATH": os.environ["PATH"], **secrets},
                capture_output=True, text=True, check=True,
            )
            self.assertEqual(output.read_text(),
                             "DEEPSEEK_API_KEY=sk-deepseek-0123456789\nOPENAI_API_KEY=sk-openai-0123456789\n")
            self.assertEqual(output.stat().st_mode & 0o777, 0o600)
            self.assertEqual(result.stdout, "provider credentials: DEEPSEEK_API_KEY, OPENAI_API_KEY\n")
            # The same file is what packaging redacts.
            self.assertEqual(MODULE.received_credentials({}, output),
                             {"DEEPSEEK_API_KEY": "sk-deepseek-0123456789", "OPENAI_API_KEY": "sk-openai-0123456789"})
        # Every name the catalog knows is an environment variable.
        providers, known = MODULE.credential_catalog()
        self.assertTrue(all(MODULE.CREDENTIAL_NAME.fullmatch(name) for name in known))
        self.assertEqual(providers["openai"], "OPENAI_API_KEY")

    def test_package_redacts_the_launchers_logs_and_hashes_what_is_kept(self):
        credentials = {"DEEPSEEK_API_KEY": "sk-deepseek-0123456789", "OPENAI_API_KEY": 'sk-"openai"-0123456789',
                       "SHORT_KEY": "abc"}
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "logs").mkdir()
            (root / "logs/engine.log").write_text("key=sk-deepseek-0123456789 and again sk-deepseek-0123456789\n")
            # As JSON escapes it, in a log the launcher captured.
            (root / "logs/compose.log").write_text(json.dumps({"env": 'OPENAI_API_KEY=sk-"openai"-0123456789'}))
            (root / "results.json").write_text('{"transcript": "abc"}\n')
            manifest = MODULE.package_bundle(root, campaign_contract(), {}, credentials)
            self.assertEqual(manifest["redaction"], {
                "credentials": {"DEEPSEEK_API_KEY": 2, "OPENAI_API_KEY": 1},
                "files": ["logs/compose.log", "logs/engine.log"],
                "too_short": ["SHORT_KEY"],
            })
            self.assertEqual((root / "logs/engine.log").read_text(),
                             "key=[redacted:DEEPSEEK_API_KEY] and again [redacted:DEEPSEEK_API_KEY]\n")
            self.assertEqual(json.loads((root / "logs/compose.log").read_text()),
                             {"env": "OPENAI_API_KEY=[redacted:OPENAI_API_KEY]"})
            # The digests are of the redacted bytes, the ones uploaded.
            for entry in manifest["files"]:
                payload = (root / entry["path"]).read_bytes()
                self.assertEqual(entry["sha256"], f"sha256:{hashlib.sha256(payload).hexdigest()}")
                self.assertNotIn(b"sk-", payload)
            self.assertNotIn("sk-", json.dumps(manifest))

    def test_package_withholds_only_a_bound_file_that_holds_a_credential(self):
        credentials = {"OPENAI_API_KEY": "sk-openai-0123456789"}
        for relative in ["results.json", "native/0123/evidence/run/attempt/transcript.json", "stack/status.json",
                         "groups/case-a/logs/engine.log"]:
            with self.subTest(relative=relative), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                (root / "logs").mkdir()
                (root / "logs/engine.log").write_text("sk-openai-0123456789\n")
                (root / "manifest.json").write_text('{"kept": true}\n')
                bound = root / relative
                bound.parent.mkdir(parents=True, exist_ok=True)
                bound.write_text('{"output": "sk-openai-0123456789"}\n')
                manifest = MODULE.package_bundle(root, campaign_contract(), {}, credentials)
                # A file bound by a digest is never rewritten: it is not uploaded.
                self.assertEqual(manifest["withheld"],
                                 [{"path": relative, "withheld": "credential", "reason": "holds OPENAI_API_KEY"}])
                self.assertFalse(bound.exists())
                # The launcher's logs are redacted, the rest kept as it was.
                self.assertEqual((root / "logs/engine.log").read_text(), "[redacted:OPENAI_API_KEY]\n")
                self.assertEqual(sorted(entry["path"] for entry in manifest["files"]), ["logs/engine.log", "manifest.json"])
                self.assertEqual(manifest["redaction"]["credentials"], {"OPENAI_API_KEY": 2})
                self.assertNotIn("sk-openai", json.dumps(manifest))
        # Without credentials nothing changes and the manifest says so.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "results.json").write_text("sk-openai-0123456789\n")
            untouched = MODULE.package_bundle(root, campaign_contract(), {})
            self.assertEqual(untouched["redaction"], {"credentials": {}, "files": [], "too_short": []})
            self.assertEqual(untouched["withheld"], [])

    def test_a_session_log_holding_the_key_is_withheld_alone_and_the_groups_runs_are_reported(self):
        """2026-10-03: a session-manager JSONL held the provider's key, and the
        whole group was refused. Now that file alone stays behind."""
        key = "sk-deepseek-0123456789abcdef"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "bundle"
            native = root / "native/execution-1"
            session = native / "evidence/session-manager/sessions/s-1.jsonl"
            session.parent.mkdir(parents=True)
            session.write_text('{"role":"user","content":"hi"}\n'
                               f'{{"role":"tool","content":"DEEPSEEK_API_KEY={key}"}}\n')
            transcript = native / "evidence/transcript.json"
            transcript.write_text('{"turns": 3}\n')
            run = {"run_id": "run-1", "status": "passed", "score": 100}
            results = {"scenarios": [{"scenario_id": "direct_answer", "case_id": "direct_answer:4404",
                                      "case": {"seed": 4404}, "runs": [run]}]}
            (root / "results.json").write_text(json.dumps(results) + "\n")
            (root / "logs").mkdir()
            (root / "logs/engine.log").write_text(f"started with {key}\n")
            (root / "stack-lock.json").write_text(json.dumps(campaign_contract()))
            credentials = Path(directory) / "provider-credentials.env"
            credentials.write_text(f"DEEPSEEK_API_KEY={key}\n")
            packaged = subprocess.run(
                ["python3", str(SCRIPT), "package", "--root", str(root), "--contract", str(root / "stack-lock.json"),
                 "--workflow", "{}", "--credentials", str(credentials), "--output", str(root / "bundle-manifest.json")],
                env={"PATH": os.environ["PATH"]}, capture_output=True, text=True)
            self.assertEqual(packaged.returncode, 0, packaged.stdout + packaged.stderr)
            withheld = "native/execution-1/evidence/session-manager/sessions/s-1.jsonl"
            self.assertIn(f"::warning::withheld {withheld} from the evidence: holds DEEPSEEK_API_KEY",
                          packaged.stdout)
            manifest = json.loads((root / "bundle-manifest.json").read_text())
            self.assertEqual(manifest["withheld"],
                             [{"path": withheld, "withheld": "credential", "reason": "holds DEEPSEEK_API_KEY"}])
            self.assertFalse(session.exists())
            # Nothing to verify it against: no file entry and no digest, so a
            # reader that checks a reference to it fails closed.
            self.assertNotIn(withheld, {entry["path"] for entry in manifest["files"]})
            self.assertNotIn("sha256", manifest["withheld"][0])
            self.assertEqual(sorted(entry["path"] for entry in manifest["files"]),
                             ["logs/engine.log", "native/execution-1/evidence/transcript.json", "results.json",
                              "stack-lock.json"])
            # The key leaves in nothing: not the tree, the manifest or the log.
            for path in root.rglob("*"):
                if path.is_file():
                    self.assertNotIn(key, path.read_text(), path)
            self.assertNotIn(key, packaged.stdout + packaged.stderr)
            # The shard reports the group's runs from what is uploaded.
            payload = Path(directory) / "shard.json"
            reported = subprocess.run(
                ["python3", str(ROOT / "scripts/report_execution.py"), "shard", "--execution-id", "e-1",
                 "--oidc-audience", "a", "--artifacts", str(root), "--campaign-id", "c", "--group-id", "g",
                 "--outcome", "success", "--output", str(payload)],
                env={"PATH": os.environ["PATH"]}, capture_output=True, text=True)
            self.assertEqual(reported.returncode, 0, reported.stderr)
            shard = json.loads(payload.read_text())
            self.assertEqual(shard["group"]["evidence"], "results")
            self.assertEqual([(entry["scenario_id"], entry["run"]) for entry in shard["runs"]], [("direct_answer", run)])

    def test_the_package_command_checks_what_its_file_and_environment_name(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "bundle"
            (root / "logs").mkdir(parents=True)
            (root / "stack-lock.json").write_text(json.dumps(campaign_contract()))
            (root / "logs/engine.log").write_text("sk-file-0123456789 sk-env-0123456789 sk-unnamed-0123456789\n")
            credentials = Path(directory) / "provider-credentials.env"
            credentials.write_text("OPENAI_API_KEY=sk-file-0123456789\nSHORT_KEY=abc\n")
            command = ["python3", str(SCRIPT), "package", "--root", str(root), "--contract",
                       str(root / "stack-lock.json"), "--workflow", "{}", "--credentials", str(credentials),
                       "--output", str(root / "bundle-manifest.json")]
            environment = {"PATH": os.environ["PATH"], "HARNESS_E2E_CREDENTIALS": "XAI_API_KEY",
                           "XAI_API_KEY": "sk-env-0123456789", "UNNAMED_API_KEY": "sk-unnamed-0123456789"}
            result = subprocess.run(command, env=environment, check=True, capture_output=True, text=True)
            self.assertEqual((root / "logs/engine.log").read_text(),
                             "[redacted:OPENAI_API_KEY] [redacted:XAI_API_KEY] sk-unnamed-0123456789\n")
            manifest = json.loads((root / "bundle-manifest.json").read_text())
            self.assertEqual(manifest["redaction"]["credentials"], {"OPENAI_API_KEY": 1, "XAI_API_KEY": 1})
            # A value too short to look for is said where the job shows it.
            self.assertIn("::warning::SHORT_KEY is shorter than 8 characters", result.stdout)
            # In a bound file it is withheld out loud, naming the file and the name.
            (root / "results.json").write_text('{"x": "sk-env-0123456789"}\n')
            withheld = subprocess.run(command, env=environment, capture_output=True, text=True)
            self.assertEqual(withheld.returncode, 0, withheld.stdout)
            self.assertIn("::warning::withheld results.json from the evidence: holds XAI_API_KEY", withheld.stdout)
            self.assertNotIn("sk-env", withheld.stdout + withheld.stderr)
            self.assertFalse((root / "results.json").exists())
            # An unreadable file cannot be checked: a refusal, not a traceback.
            (root / "results.json").write_text("{}\n")
            (root / "results.json").chmod(0)
            try:
                if os.access(root / "results.json", os.R_OK):
                    self.skipTest("running as a user who reads anything")
                unreadable = subprocess.run(command, env=environment, capture_output=True, text=True)
                self.assertEqual(unreadable.returncode, 2)
                self.assertIn("error: [Errno 13]", unreadable.stdout)
            finally:
                (root / "results.json").chmod(0o644)

    def test_package_rejects_symlinks(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            outside = root.parent / f"{root.name}-outside.json"
            outside.write_text("{}\n")
            try:
                (root / "linked.json").symlink_to(outside)
                with self.assertRaisesRegex(ValueError, "contains symlink"):
                    MODULE.package_bundle(root, campaign_contract(), {})
            finally:
                outside.unlink(missing_ok=True)

    def test_a_template_project_gets_the_runner_through_compose_add(self):
        """A template is brought up as it stands and only the runner is asked
        for, so the engine installs what the runner needs — nothing is declared
        on its behalf, and no template role is passed to be expanded."""
        source = RUNNER_SCRIPT.read_text()
        start = source.index("failure_phase=project_assembly")
        block = source[start:source.index("failure_phase=project_start", start)]
        start = block.index('if [[ -n "$project_template" ]]')
        template_branch = block[start:block.index("else", start)]
        # Only the runner, at the version the scaffold gave it; no template role.
        self.assertIn('roots --compose "$compose_file" | grep \'^harness-e2e@\'', template_branch)
        self.assertIn('add_args+=("worker=$runner_root")', template_branch)
        # One add assembles the project; preparation's second asks only for
        # what no graph brought.
        self.assertEqual(block.count("compose_trigger compose::add"), 2)
        self.assertNotIn("exact-stack-scaffold", block)
        self.assertIn("await_compose_add", block)
        self.assertNotIn("runner_dependencies", MODULE.__dict__)

    def test_stack_start_retries_only_transient_package_downloads(self):
        source = RUNNER_SCRIPT.read_text()
        start = source.index("start_compose() {")
        function = source[start:source.index("\n}\n\nproject_trigger", start) + 3]
        transient_error = json.dumps({
            "code": "PACKAGE_DOWNLOAD_FAILED",
            "message": "container 'ade': could not download artifact: HTTP status server error (500 Internal Server Error) for url",
            "stacktrace": None,
        }, indent=2)
        cases = (
            ("transient_then_ok", 0, 2, transient_error, ""),
            ("exhausted", 1, 3, "PACKAGE_DOWNLOAD_FAILED: request timed out", "exhausted 3 attempts"),
            ("missing", 1, 1, "PACKAGE_DOWNLOAD_FAILED: download answered HTTP status 404", "failed on attempt 1"),
            ("corrupt", 1, 1, "PACKAGE_DOWNLOAD_FAILED: archive decode failed: unexpected EOF", "failed on attempt 1"),
            ("auth", 1, 1, "PACKAGE_DOWNLOAD_FAILED: download answered HTTP 403", "failed on attempt 1"),
            ("config", 42, 1, "CONFIG_INVALID: dependency answered HTTP 500", "failed on attempt 1"),
        )
        shell = r'''set -Eeuo pipefail
artifact_dir=$1
mkdir -p "$artifact_dir/stack" "$artifact_dir/logs"
failure_reason=""
attempts=0
log() { :; }
sleep() { printf '%s\n' "$1" >>"$artifact_dir/delays"; }
compose_trigger() {
  attempts=$((attempts + 1))
  printf '%s\n' "$*" >>"$artifact_dir/calls"
  if [[ "$MODE" != transient_then_ok ]] || ((attempts == 1)); then
    printf '%s\n' "$ERROR_MESSAGE" >&2
    return "$ERROR_CODE"
  fi
  printf '{"status":"ok"}\n'
}
'''
        for mode, expected_code, expected_attempts, message, reason in cases:
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                command = shell + function + r'''
if start_compose '{}'; then status=0; else status=$?; fi
printf '%s\n' "$attempts" >"$artifact_dir/attempts"
printf '%s\n' "$failure_reason" >"$artifact_dir/reason"
exit "$status"
'''
                result = subprocess.run(
                    ["bash", "-c", command, "runner", str(root)],
                    env={**os.environ, "MODE": mode, "ERROR_MESSAGE": message,
                         "ERROR_CODE": str(expected_code or 1)}, capture_output=True, text=True,
                )
                self.assertEqual(result.returncode, expected_code, result.stderr)
                self.assertEqual(int((root / "attempts").read_text()), expected_attempts)
                self.assertEqual((root / "calls").read_text().splitlines(),
                                 ["compose::up --json {}"] * expected_attempts)
                failed_attempts = expected_attempts - (mode == "transient_then_ok")
                self.assertEqual(result.stderr.count(message), failed_attempts)
                for attempt in range(1, expected_attempts + 1):
                    expected_log = "" if mode == "transient_then_ok" and attempt == 2 else message
                    self.assertEqual((root / f"logs/compose-up-attempt-{attempt}.log").read_text().strip(), expected_log)
                recorded_reason = (root / "reason").read_text().strip()
                if reason:
                    self.assertIn(reason, recorded_reason)
                else:
                    self.assertEqual(recorded_reason, "")
                delays = (root / "delays").read_text().splitlines() if (root / "delays").exists() else []
                self.assertEqual(delays, ["5", "10"][:expected_attempts - 1])
                if mode == "transient_then_ok":
                    self.assertEqual(json.loads((root / "stack/up.json").read_text()), {"status": "ok"})

    def test_a_group_starts_the_locked_stack_frozen_and_preparation_only_assembles_it(self):
        """What the launcher does with the lock, without an engine: the frozen
        decision, compose::add only where a project is still to be assembled,
        and preparation stopping once the stack and its lock exist."""
        source = RUNNER_SCRIPT.read_text()
        decide = source[source.index("if [[ -n \"$assemble_only\" ]]; then"):source.index("profile_assets=")]
        start = source.index("failure_phase=project_assembly")
        assembly = source[start:source.index("# Group stack is now up", start)]
        stubs = """set -Eeuo pipefail
artifact_dir=$1
contract_path=$1/contract.json
compose_file=$1/$3/worker-compose.yaml
contract_tool=$2
log() { :; }
await_compose_add() { :; }
export_compose() { :; }
env_file=$1/all.env
python3() {
  if [[ "$2" == locked-workers ]]; then printf '[]\n'
  # Scoping itself is proven apart; here, what the launcher does with it.
  elif [[ "$2" == scope-credentials ]]; then [[ -z "${SCOPED:-}" ]] || printf '%s\n' "$SCOPED"
  else command python3 "$@"; fi
}
compose_trigger() {
  printf '%s\\n' "$*" >>"$artifact_dir/calls"
  # Harness's graph brings the Directory when the case says so.
  if [[ -n "${BRINGS:-}" && "$*" == *"worker=harness@"* ]]; then cat "$BRINGS" >>"$compose_file"; fi
  echo '{"status":"ok"}'
}
start_compose() { compose_trigger compose::up --json "$1" >"$artifact_dir/stack/up.json"; }
"""
        compose = {"containers": {
            "harness": {"worker": "package://harness", "version": "latest"},
            "harness-e2e": {"worker": "package://harness-e2e", "version": "0.12.3"},
            "provider-deepseek": {"worker": "package://provider-deepseek", "version": "latest"},
        }}
        directory_from_graph = {"worker": "package://api.workers.iii.dev/iii-directory", "version": "1.2.29"}
        cases = (
            # (lock in contract, assemble_only, project template, agent profile,
            #  Directory already in the file) -> (frozen, calls)
            (True, "", "", False, False, "true", ["compose::up --json"]),
            (False, "1", "", False, False, "false", ["compose::add file="]),
            # With an agent profile the Directory is asked for on its own only
            # when no graph brought it, never alongside Harness.
            (False, "1", "", True, False, "false", ["compose::add file=", "compose::add file="]),
            (False, "1", "", True, True, "false", ["compose::add file="]),
            # Preparation assembles the stack itself, never a template project.
            (False, "1", "linkly-agentic", False, False, "false", ["compose::add file="]),
            (True, "", "linkly-agentic", False, False, "false", ["compose::add file=", "compose::up --json"]),
            # A template whose runner is built from a commit has nothing to ask for.
            (True, "", "linkly-agentic", False, False, "false", ["compose::up --json"], "runner"),
            # What a worker built from a commit depends on is held, not asked.
            (False, "1", "", False, False, "false", ["compose::add file="], "harness"),
            # Unless nothing else is left: then at the versions it holds.
            (False, "1", "", False, False, "false", ["compose::add file="], "everything"),
            # A dependency the stack pins itself (another worker starts after
            # it) is held as well, so only the roots are asked for.
            (False, "1", "", False, False, "false", ["compose::add file="], "dependencies"),
            # A consumer compose::add wrote gets its credentials before the
            # runs, by one project-wide restart; none, and nothing restarts.
            (True, "", "", False, False, "true", ["compose::restart file=", "compose::up --json"], "scoped"),
        )
        for locked, assemble_only, template, profile, brought, frozen, calls, *pinned in cases:
            with self.subTest(locked=locked, assemble_only=assemble_only, template=template,
                              profile=profile, brought=brought), \
                    tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                # A template project lives in the run tree, a stack in the evidence.
                project = "project" if template and not assemble_only else "stack"
                (root / "stack").mkdir()
                (root / project).mkdir(exist_ok=True)
                declared = json.loads(json.dumps(compose))
                commits = None
                if pinned == ["runner"]:
                    declared["containers"]["harness-e2e"] = {"worker": "path:///built/harness-e2e"}
                    commits = {"harness-e2e": {"worker": "harness-e2e", "dependencies": []}}
                elif pinned in (["harness"], ["everything"]):
                    declared["containers"]["harness"] = {"worker": "path:///built/harness"}
                    declared["containers"]["llm-router"] = {"worker": "package://llm-router", "version": "1.4.27"}
                    commits = {"harness": {"worker": "harness", "dependencies": ["llm-router"]}}
                    if pinned == ["everything"]:
                        declared["containers"]["harness-e2e"] = {"worker": "path:///built/harness-e2e"}
                        commits["harness-e2e"] = {"worker": "harness-e2e", "dependencies": []}
                elif pinned == ["dependencies"]:
                    declared["containers"]["harness"] = {"worker": "package://harness", "version": "1.8.44",
                                                         "start_after": ["llm-router"]}
                    declared["containers"]["llm-router"] = {"worker": "package://llm-router", "version": "1.4.36"}
                (root / project / "worker-compose.yaml").write_text(yaml.safe_dump(declared))
                (root / "brings.yaml").write_text(
                    yaml.safe_dump({"containers": {"iii-directory": directory_from_graph}}).split("\n", 1)[1]
                )
                (root / "contract.json").write_text(json.dumps({
                    "runtime": {"lock": lock_of({}) if locked else None, "commits": commits},
                    "suite": {"subject": {"provider": "deepseek"}},
                }))
                variables = (f"assemble_only={assemble_only!r}\nproject_template={template!r}\n"
                             f"profile_assets={str(profile).lower()}\n")
                result = subprocess.run(
                    ["bash", "-c", stubs + variables + decide + 'printf "%s\\n" "$frozen" >"$artifact_dir/frozen"\n' + assembly,
                     "runner", str(root), str(SCRIPT), project],
                    capture_output=True, text=True,
                    env={**os.environ, "BRINGS": str(root / "brings.yaml") if brought else "",
                         "SCOPED": "provider-deepseek" if pinned == ["scoped"] else ""},
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual((root / "frozen").read_text().strip(), frozen)
                made = (root / "calls").read_text().splitlines()
                self.assertEqual(len(made), len(calls), made)
                for call, expected in zip(made, calls):
                    self.assertTrue(call.startswith(expected), (call, expected))
                if frozen == "true":
                    self.assertEqual(json.loads((root / "stack/add.json").read_text())["status"], "skipped")
                    self.assertEqual(Path(root / "stack/credentials-restart.json").exists(), pinned == ["scoped"])
                    self.assertIn('"frozen":true', made[-1])
                if assemble_only:
                    self.assertFalse(any("compose::up" in call for call in made), "preparation stops at the lock")
                if pinned == ["runner"]:
                    self.assertEqual(json.loads((root / "stack/add.json").read_text())["status"], "skipped")
                elif pinned == ["everything"]:
                    self.assertTrue(made[0].endswith("worker=llm-router@1.4.27"), made[0])
                    self.assertNotIn("worker=provider-deepseek", made[0])
                elif pinned == ["harness"]:
                    self.assertIn("worker=harness-e2e@0.12.3", made[0])
                    self.assertNotIn("worker=harness@", made[0])
                    self.assertNotIn("worker=llm-router", made[0])
                elif pinned == ["dependencies"]:
                    self.assertIn("worker=harness@1.8.44", made[0])
                    self.assertNotIn("llm-router", made[0])
                elif project == "project":
                    self.assertIn("worker=harness-e2e@0.12.3", made[0])
                    self.assertNotIn("worker=harness@", made[0])
                elif not locked:
                    self.assertIn("worker=harness@latest", made[0])
                    # What the executor only needs to exist is never asked
                    # for next to Harness: its graph pins them.
                    self.assertNotIn("worker=iii-directory", made[0])
                    self.assertNotIn("worker=provider-deepseek", made[0])
                if len(made) == 2 and assemble_only:
                    self.assertTrue(made[1].endswith("worker=iii-directory"), made[1])

    def test_identity_travels_verbatim_while_requested_values_keep_their_shape(self):
        contract = campaign_contract()
        contract.update({
            "schema": "rc-e2e/v3-preview",
            "campaign_id": "nightly-2026-09",
            "execution_id": "run 41",
            "idempotency_key": "whatever the dispatcher wants",
            "stack_revision": "main",
        })
        validated = MODULE.validate_contract(contract)
        self.assertEqual(validated["campaign_id"], "nightly-2026-09")
        self.assertEqual(validated["stack_revision"], "main")

    def test_only_identity_and_integrity_are_still_checked(self):
        # The audience reaches the token exchange; the digest is what the CLI
        # download is checked against. Everything else is the dispatcher's.
        cases = (
            (("security", "oidc_audience"), "not an audience!", "unsupported characters"),
            (("runtime", "cli", "sha256"), "latest", "sha256:<64 lowercase hex>"),
        )
        for path, value, expected in cases:
            with self.subTest(field=".".join(path)):
                contract = campaign_contract()
                contract["runtime"]["template"] = {
                    "id": "linkly-agentic", "repository": "iii-hq/templates",
                    "ref": "main", "revision": "c" * 40,
                }
                target = contract
                for key in path[:-1]:
                    target = target[key]
                target[path[-1]] = value
                with self.assertRaisesRegex(ValueError, expected):
                    MODULE.validate_contract(contract)


class KitAssetTests(unittest.TestCase):
    def test_multiple_bundle_receipts_preserve_the_compose_namespace(self):
        source = RUNNER_SCRIPT.read_text()
        function = source[source.index("load_profile_assets() {"):source.index("wait_for_profiles() {")]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "artifacts/stack").mkdir(parents=True)
            (root / "artifacts/stack/declared-workers.json").write_text(json.dumps([
                {"worker": "harness", "version": "1.2.3"},
                {"worker": "browser", "version": "2.3.4"},
            ]))
            shell = r'''set -Eeuo pipefail
run_root=$1
artifact_dir=$1/artifacts
project_dir=$1/project
namespace=group-namespace
iii_failed=$1/iii-failed
fail() { printf '%s\n' "$1" >&2; return 1; }
project_trigger() {
  test "$namespace" = group-namespace
  worker=$(jq -r .worker <<<"$2")
  version=$(jq -r .version <<<"$2")
  printf '%s\n' "$worker" >>"$artifact_dir/calls"
  mkdir -p "$project_dir/.iii/registry-skills/$worker"
  printf '# Skill\n' >"$project_dir/.iii/registry-skills/$worker/SKILL.md"
  jq -cn --arg namespace "$worker" --arg version "$version" \
    '{namespace:$namespace,skills_written:["SKILL.md"],source:{version:$version}}'
}
'''
            result = subprocess.run(
                ["bash", "-c", shell + function +
                 'load_profile_assets\ntest "$namespace" = group-namespace\n', "runner", str(root)],
                capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((root / "artifacts/calls").read_text().splitlines(), ["harness", "browser"])

    def test_kit_preparation_reloads_profile_roots_before_downloading_assets(self):
        source = RUNNER_SCRIPT.read_text()
        start = source.index('if [[ -n "$assemble_only" ]]; then', source.index("failure_phase=project_assembly"))
        block = source[start:source.index("export_compose", start)]
        configured = block.index("configure-profile-root")
        restarted = block.index("compose::restart", configured)
        bundles = block.index("load_profile_assets", restarted)
        installed = block.index("directory::download-kit", bundles)
        self.assertLess(configured, restarted)
        self.assertLess(restarted, bundles)
        self.assertLess(bundles, installed)
        self.assertNotIn("compose::down", block[configured:bundles])

    def test_kit_assembly_keeps_the_directory_from_installing_the_base_kit_by_itself(self):
        # The Directory compose::add starts installs iii/base three seconds after it boots,
        # under its default skills folder, unless the lock already says the kit was removed.
        source = RUNNER_SCRIPT.read_text()
        seed = source.index("removed:\\n- iii/base")
        start = source.rindex("\nif ", 0, seed) + 1
        block = source[start:source.index("\nfi\n", seed) + 4]
        self.assertLess(source.index('"$contract_tool" project "${project_args[@]}"'), start)
        self.assertLess(seed, source.index("compose_trigger compose::add"))
        self.assertLess(seed, source.index("failure_phase=engine_start"))
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            project, kit = root / "project", root / "kit"
            project.mkdir()

            def assemble(assemble_only="1", kits_requested="1"):
                subprocess.run(["bash", "--norc", "-euc", block], check=True, stdin=subprocess.DEVNULL, env={
                    "PATH": os.environ["PATH"], "assemble_only": assemble_only,
                    "kits_requested": kits_requested, "project_dir": str(project)})
                return (project / "kits.lock").read_text() if (project / "kits.lock").exists() else None

            # A group that starts the frozen stack, and a stack with no kits, keep the Directory's own way.
            self.assertIsNone(assemble(assemble_only=""))
            self.assertIsNone(assemble(kits_requested="0"))
            # The lock the script writes is one the tools read: no kit, no profile.
            self.assertEqual(yaml.safe_load(assemble()), {"version": 1, "kits": {}, "removed": ["iii/base"]})
            self.assertEqual(MODULE.kit_agent_ids(project / "kits.lock"), [])
            # A lock the project already has is left as it is.
            (project / "kits.lock").write_text("version: 1\nkits: {}\nremoved:\n- iii/base\n- iii/other\n")
            self.assertIn("iii/other", assemble())
            (kit / "agents").mkdir(parents=True)
            (kit / "iii.kit.yaml").write_text("name: iii/base\nversion: 0.1.3\n")
            (kit / "agents/default.md").write_text("# default\n")
            MODULE.install_path_kit(project, kit, "commit:iii-hq/workers/kits/base@" + "a" * 40)
            lock = yaml.safe_load((project / "kits.lock").read_text())
            self.assertEqual((sorted(lock["kits"]), lock["removed"]), (["iii/base"], ["iii/other"]))
            (project / "kits.lock").write_text("version: 1\nkits: {}\nremoved:\n- iii/base\n")
            MODULE.install_path_kit(project, kit)
            self.assertNotIn("removed", yaml.safe_load((project / "kits.lock").read_text()))

    def test_kit_assets_refuse_a_lock_that_lists_a_file_the_project_does_not_hold(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            project = root / "project"
            (project / "agents").mkdir(parents=True)
            (project / "agents/default.md").write_text("# default\n")
            skill = project / ".iii/registry-skills/iii/base/claude-code/iii-backend/SKILL.md"
            digest = lambda text: hashlib.sha256(text.encode()).hexdigest()
            default, backend, other = digest("# default\n"), digest("# backend\n"), digest("# another kit's text\n")

            def lock(skill_entry, extra=""):
                (project / "kits.lock").write_text(f"""version: 1
kits:
  iii/base:
    files:
      agents/default.md: {{sha256: {default}}}
      skills/iii/base/claude-code/iii-backend/SKILL.md: {skill_entry}
      claude-skills/iii-backend/SKILL.md: {{sha256: {digest("a copy outside the project")}}}
{extra}""")

            # The Directory installed the kit before its skills folder moved: listed, and not here.
            lock(f"{{sha256: {backend}}}")
            with self.assertRaisesRegex(ValueError, "kits.lock lists .iii/registry-skills/iii/base/claude-code/"
                                                    "iii-backend/SKILL.md for iii/base, and the project does not hold it"):
                MODULE.kit_assets(project, root / "missing")
            self.assertFalse((root / "missing").exists())
            skill.parent.mkdir(parents=True)
            skill.write_text("# another kit's text\n")
            with self.assertRaisesRegex(ValueError, "for iii/base, and the project holds other bytes there"):
                MODULE.kit_assets(project, root / "other-bytes")
            # A file the install left to its owner is not this kit's to answer for.
            lock(f"{{sha256: {backend}, skipped: true}}")
            MODULE.kit_assets(project, root / "skipped")
            # A path two kits list holds the bytes of one of them.
            lock(f"{{sha256: {backend}}}", f"""  iii/app:
    files:
      skills/iii/base/claude-code/iii-backend/SKILL.md: {{sha256: {other}}}
""")
            MODULE.kit_assets(project, root / "either")
            skill.write_text("# backend\n")
            lock(f"{{sha256: {backend}}}")
            manifest = MODULE.kit_assets(project, root / "complete")
            self.assertEqual([item["path"] for item in manifest["files"]],
                             ["agents/default.md", ".iii/registry-skills/iii/base/claude-code/iii-backend/SKILL.md"])

    def test_native_kit_profiles_include_owned_children_and_selected_wrapper(self):
        with tempfile.TemporaryDirectory() as directory:
            lock = Path(directory) / "kits.lock"
            lock.write_text("""version: 1
kits:
  iii/deepwork:
    files:
      agents/deepwork-lead.md: {sha256: abc}
      agents/deepwork-worker.md: {sha256: def}
      agents/template-owned.md: {sha256: 123, skipped: true}
      skills/iii/deepwork/SKILL.md: {sha256: 456}
""")
            self.assertEqual(MODULE.kit_agent_ids(lock, "deepwork-e2e"),
                             ["deepwork-e2e", "deepwork-lead", "deepwork-worker"])

    def run_profile_preflight(self, root, answers):
        """`wait_for_profiles` over three ids, each answered by `answers[id]`
        (a JSON receipt, or None for a profile the Directory does not have)."""
        source = RUNNER_SCRIPT.read_text()
        start = source.index("wait_for_profiles() {")
        function = source[start:source.index("# `compose::add`", start)]
        (root / "stack").mkdir(exist_ok=True)
        (root / "answers.json").write_text(json.dumps(answers))
        shell = r'''set -Eeuo pipefail
artifact_dir=$1
sleep() { SECONDS=$((SECONDS + 60)); }
fail() { printf '%s\n' "$1" >&2; return 1; }
log() { printf '%s\n' "$1" >>"$artifact_dir/log"; }
project_trigger() {
  id=$(jq -r .id <<<"$2")
  printf '%s\n' "$id" >>"$artifact_dir/calls"
  jq -ce --arg id "$id" '.[$id] // empty' "$artifact_dir/answers.json"
}
'''
        return subprocess.run(
            ["bash", "-c", shell + function +
             "wait_for_profiles <<'EOF'\ndeepwork-lead\ndeepwork-impl\ndeepwork-worker\nEOF\n",
             "runner", str(root)], capture_output=True, text=True,
        )

    def test_profile_preflight_checks_every_id_and_rejects_invalid_child(self):
        valid = {"deepwork-lead": {"id": "deepwork-lead"}, "deepwork-impl": {"id": "deepwork-impl"}}
        for case, answer in {
            "missing": None,
            "wrong id": {"id": "deepwork-other"},
            "inheritance error": {"id": "deepwork-worker", "inheritance_error": "parent deepwork-base not found"},
            "unknown skills": {"id": "deepwork-worker", "unknown_skills": ["missing-skill"]},
        }.items():
            with self.subTest(case), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                answers = {**valid, **({"deepwork-worker": answer} if answer else {})}
                result = self.run_profile_preflight(root, answers)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("deepwork-worker has unresolved inheritance or skills", result.stderr)
                self.assertEqual(set((root / "calls").read_text().splitlines()),
                                 {"deepwork-lead", "deepwork-impl", "deepwork-worker"})

    def test_profile_preflight_accepts_functions_unavailable_in_the_stack_as_a_warning(self):
        # The Directory reports unknown_functions as a warning; the Harness
        # renders them unavailable.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            answers = {"deepwork-lead": {"id": "deepwork-lead"}, "deepwork-impl": {"id": "deepwork-impl"},
                       "deepwork-worker": {"id": "deepwork-worker", "unknown_functions": ["http::status"]}}
            result = self.run_profile_preflight(root, answers)
            self.assertEqual(result.returncode, 0, result.stderr)
            receipt = json.loads((root / "stack/profiles/deepwork-worker.json").read_text())
            self.assertEqual(receipt["unknown_functions"], ["http::status"])
            self.assertIn("deepwork-worker", (root / "log").read_text())
            self.assertIn("http::status", (root / "log").read_text())

    def test_kit_cannot_change_an_existing_worker_source_or_version(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            before = root / "before.lock"
            after = root / "after.lock"
            before.write_text("""version: 1
containers:
  harness:
    worker: package://harness
    resolved: {version: 1.8.54}
""")
            after.write_text("""version: 1
containers:
  harness:
    worker: package://harness
    resolved: {version: 1.8.54}
  kanban:
    worker: package://kanban
    resolved: {version: 0.1.21}
""")
            MODULE.assert_lock_preserves_workers(before, after)
            after.write_text(after.read_text().replace("1.8.54", "1.9.0"))
            with self.assertRaisesRegex(ValueError, "harness"):
                MODULE.assert_lock_preserves_workers(before, after)

    def test_locked_workers_use_resolved_versions_instead_of_requested_ranges(self):
        with tempfile.TemporaryDirectory() as directory:
            lock = Path(directory) / "worker-compose.lock"
            lock.write_text("""version: 1
containers:
  harness:
    worker: package://harness
    requested: latest
    resolved: {name: harness, version: 1.8.54}
  kanban:
    worker: package://kanban
    requested: ^0.1.21
    resolved: {name: kanban, version: 0.1.24}
  local:
    worker: path://./local
    resolved: {name: local, version: 0.0.1}
""")
            self.assertEqual(MODULE.locked_registry_workers(lock), [
                {"worker": "harness", "version": "1.8.54"},
                {"worker": "kanban", "version": "0.1.24"},
            ])

    def test_kit_assembly_configures_the_directory_brought_by_the_native_graph(self):
        manifest = {"containers": {"directory": {
            "worker": "package://api.workers.iii.dev/iii-directory", "version": "1.2.29",
        }}}
        MODULE.configure_directory_profile_root(manifest, Path("/private/project"), "e2e-prepare")
        directory = manifest["containers"]["directory"]
        self.assertEqual(directory["config_name"], "e2e-prepare-directory")
        self.assertEqual(directory["config_override"]["agents_folder"], "/private/project/agents")
        self.assertEqual(directory["config_override"]["skills_folder"],
                         "/private/project/.iii/registry-skills")
        MODULE.clear_directory_profile_root(manifest)
        self.assertNotIn("config_override", directory)
        with self.assertRaisesRegex(ValueError, "brings no iii-directory"):
            MODULE.configure_directory_profile_root({"containers": {}}, Path("/private/project"), "e2e-prepare")

    def test_path_kit_install_writes_a_lock_the_kit_readers_accept(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            kit = root / "kit"
            (kit / "agents").mkdir(parents=True)
            (kit / "iii.kit.yaml").write_text("name: iii/deepwork\nversion: 0.9.0\nworkers:\n  harness: ^1.9.0\n")
            (kit / "agents/deepwork.md").write_text("# lead\n")
            (kit / "agents/deepwork-impl.md").write_text("# impl\n")
            project = root / "project"
            project.mkdir()
            MODULE.install_path_kit(project, kit)
            lock = yaml.safe_load((project / "kits.lock").read_text())["kits"]["iii/deepwork"]
            self.assertEqual((lock["version"], lock["source"], lock["directory"]), ("0.9.0", "path", str(kit)))
            self.assertEqual(lock["files"]["agents/deepwork.md"]["sha256"],
                             hashlib.sha256(b"# lead\n").hexdigest())
            self.assertEqual(MODULE.kit_agent_ids(project / "kits.lock", "e2e"),
                             ["deepwork", "deepwork-impl", "e2e"])
            manifest = MODULE.kit_assets(project, root / "snapshot")
            self.assertEqual([item["path"] for item in manifest["files"]],
                             ["agents/deepwork-impl.md", "agents/deepwork.md"])
            (kit / "agents/deepwork.md").write_text("# changed\n")
            MODULE.install_path_kit(project, kit)
            again = MODULE.kit_assets(project, root / "snapshot2")
            self.assertNotEqual(manifest["files"], again["files"])
            self.assertNotEqual(manifest["lock_sha256"], again["lock_sha256"])
            entry = "commit:iii-hq/workers/kits/deepwork@" + "c" * 40
            MODULE.install_path_kit(project, kit, entry)
            lock = yaml.safe_load((project / "kits.lock").read_text())["kits"]["iii/deepwork"]
            self.assertEqual((lock["requested"], lock["source"]), (entry, "commit"))
            self.assertNotIn("directory", lock)
            self.assertEqual(MODULE.kit_assets(project, root / "snapshot3")["files"], again["files"])
            compose_lock = root / "worker-compose.lock"
            compose_lock.write_text("containers:\n  e2e:\n    worker: package://harness-e2e\n")
            with self.assertRaisesRegex(ValueError, "needs harness, which the stack does not run"):
                MODULE.install_path_kit(project, kit, entry, compose_lock)
            # A Harness built from a commit is a path:// container the lock never lists.
            (root / "worker-compose.yaml").write_text(
                "containers:\n  harness:\n    worker: path:///builds/harness\n")
            MODULE.install_path_kit(project, kit, entry, compose_lock)
            (root / "worker-compose.yaml").unlink()
            compose_lock.write_text("containers:\n  app:\n    worker: package://api.workers.iii.dev/harness\n")
            MODULE.install_path_kit(project, kit, entry, compose_lock)

    def test_path_kit_install_puts_skills_where_the_directory_does(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            kit = root / "kit"
            skill = kit / "skills/claude-code/iii-backend/SKILL.md"
            (kit / "agents").mkdir(parents=True)
            skill.parent.mkdir(parents=True)
            (kit / "iii.kit.yaml").write_text("name: iii/base\nversion: 0.1.0\n")
            (kit / "agents/default.md").write_text("# default\n")
            skill.write_text("# backend\n")
            project = root / "project"
            project.mkdir()
            MODULE.install_path_kit(project, kit)
            installed = ".iii/registry-skills/iii/base/claude-code/iii-backend/SKILL.md"
            self.assertEqual((project / installed).read_text(), "# backend\n")
            digest = hashlib.sha256(b"# backend\n").hexdigest()
            files = yaml.safe_load((project / "kits.lock").read_text())["kits"]["iii/base"]["files"]
            self.assertEqual(files["skills/iii/base/claude-code/iii-backend/SKILL.md"], {"sha256": digest})
            self.assertEqual(sorted(files), ["agents/default.md", "skills/iii/base/claude-code/iii-backend/SKILL.md"])
            self.assertEqual(MODULE.kit_agent_ids(project / "kits.lock"), ["default"])
            manifest = MODULE.kit_assets(project, root / "snapshot")
            self.assertIn({"path": installed, "sha256": f"sha256:{digest}"}, manifest["files"])
            self.assertEqual((root / "snapshot" / installed).read_text(), "# backend\n")

            outside = root / "outside"
            outside.mkdir()
            for index, link in enumerate((".iii", ".iii/registry-skills", ".iii/registry-skills/iii", installed)):
                with self.subTest(link=link):
                    other = root / f"other{index}"
                    (other / link).parent.mkdir(parents=True)
                    (other / link).symlink_to(outside)
                    with self.assertRaisesRegex(ValueError, "destination must not contain symlinks"):
                        MODULE.install_path_kit(other, kit)
                    self.assertEqual(list(outside.iterdir()), [])
            for name in ("base", "iii/base/more", "iii/..", "/base", "iii\\x/base"):
                with self.subTest(name=name), self.assertRaisesRegex(ValueError, "must be <handle>/<kit>"):
                    (kit / "iii.kit.yaml").write_text(f"name: {name}\nversion: 0.1.0\n")
                    MODULE.install_path_kit(project, kit)
            (kit / "iii.kit.yaml").write_text("name: iii/base\nversion: 0.1.0\n")
            extra = kit / "skills/claude-code/extra"
            extra.write_text("not a skill\n")
            with self.assertRaisesRegex(ValueError, "regular Markdown files: skills/claude-code/extra"):
                MODULE.install_path_kit(project, kit)
            extra.unlink()
            extra.symlink_to("iii-backend")
            with self.assertRaisesRegex(ValueError, "must not be symlinks: skills/claude-code/extra"):
                MODULE.install_path_kit(project, kit)
            extra.unlink()
            (kit / "skills").rename(root / "moved")
            (kit / "skills").symlink_to(root / "moved")
            with self.assertRaisesRegex(ValueError, "not a symlink"):
                MODULE.install_path_kit(project, kit)
            (kit / "skills").unlink()
            (kit / "skills").write_text("a file\n")
            with self.assertRaisesRegex(ValueError, "must be a directory"):
                MODULE.install_path_kit(project, kit)
            (kit / "skills").unlink()
            (kit / "skills").mkdir()
            MODULE.install_path_kit(project, kit)
            files = yaml.safe_load((project / "kits.lock").read_text())["kits"]["iii/base"]["files"]
            self.assertEqual(list(files), ["agents/default.md"])
            # The kit it replaced had a skill: it is gone from the disk and from what is frozen.
            self.assertFalse((project / installed).exists())
            self.assertNotIn(installed, [file["path"] for file in MODULE.kit_assets(project, root / "after")["files"]])

            # A skill the replacement renames: the new one is there, the old one is not, and nothing
            # outside the kit's own folder is touched.
            other = project / ".iii/registry-skills/harness/SKILL.md"
            other.parent.mkdir(parents=True)
            other.write_text("# a worker's\n")
            (kit / "skills/old").mkdir()
            (kit / "skills/old/SKILL.md").write_text("# old\n")
            MODULE.install_path_kit(project, kit)
            (kit / "skills/old").rename(kit / "skills/new")
            MODULE.install_path_kit(project, kit)
            self.assertEqual(sorted(path.relative_to(project).as_posix()
                                    for path in (project / ".iii/registry-skills").rglob("*.md")),
                             [".iii/registry-skills/harness/SKILL.md", ".iii/registry-skills/iii/base/new/SKILL.md"])

    def test_kit_assets_are_hashed_exported_and_restored_without_runtime_paths(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            project = root / "project"
            (project / "agents").mkdir(parents=True)
            (project / ".iii/registry-skills/iii/deepwork").mkdir(parents=True)
            (project / ".iii/registry-skills/harness").mkdir(parents=True)
            (project / "kits.lock").write_text("version: 1\nkits: {}\n")
            (project / "agents/deepwork.md").write_text("---\nid: deepwork\n---\n")
            (project / ".iii/registry-skills/iii/deepwork/SKILL.md").write_text("# Deepwork\n")
            marker = project / ".iii/registry-skills/harness/.iii-skill-complete"
            marker.write_text('{"worker":"harness","version":"1.8.61"}\n')

            snapshot = root / "snapshot"
            manifest = MODULE.kit_assets(project, snapshot)
            contract = campaign_contract()
            contract["runtime"]["kits"] = {
                "requested": ["iii/deepwork@0.4.3"],
                "lock": {"version": 1, "kits": {}},
                "lock_sha256": manifest["lock_sha256"],
                "assets": manifest["files"],
            }
            MODULE.validate_contract(contract)
            for requested, valid in ((f"commit:iii-hq/workers/kits/deepwork@{'d' * 40}", True),
                                     (f"commit:iii-hq/workers/kits/deepwork@{'d' * 12}", False),
                                     (f"commit:../../x/y@{'d' * 40}", False),
                                     (f"commit:o/r/kits//x@{'d' * 40}", False)):
                with self.subTest(requested=requested):
                    other = json.loads(json.dumps(contract))
                    other["runtime"]["kits"]["requested"] = [requested]
                    if valid:
                        MODULE.validate_contract(other)
                    else:
                        with self.assertRaises(ValueError):
                            MODULE.validate_contract(other)
            restored = root / "restored"
            (restored / "agents").mkdir(parents=True)
            (restored / ".iii/registry-skills/iii/deepwork").mkdir(parents=True)
            (restored / ".iii/registry-skills/harness").mkdir(parents=True)
            (restored / "kits.lock").write_text("old lock")
            (restored / "agents/deepwork.md").write_text("template profile")
            (restored / ".iii/registry-skills/iii/deepwork/SKILL.md").write_text("old skill")
            (restored / ".iii/registry-skills/harness/.iii-skill-complete").write_text("old marker")
            MODULE.restore_kit_assets(contract, snapshot, restored)

            self.assertEqual((restored / "kits.lock").read_bytes(), (project / "kits.lock").read_bytes())
            self.assertEqual((restored / "agents/deepwork.md").read_bytes(),
                             (project / "agents/deepwork.md").read_bytes())
            self.assertEqual((restored / ".iii/registry-skills/iii/deepwork/SKILL.md").read_bytes(),
                             (project / ".iii/registry-skills/iii/deepwork/SKILL.md").read_bytes())
            self.assertEqual((restored / ".iii/registry-skills/harness/.iii-skill-complete").read_bytes(),
                             marker.read_bytes())
            self.assertNotIn(str(root), json.dumps(contract["runtime"]["kits"]))

            (snapshot / ".iii/registry-skills/harness/.iii-skill-complete").write_text("changed")
            other = root / "other"
            other.mkdir()
            with self.assertRaisesRegex(ValueError, "digest mismatch"):
                MODULE.restore_kit_assets(contract, snapshot, other)

    def test_kit_asset_export_rejects_symlinks(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            project = root / "project"
            (project / "agents").mkdir(parents=True)
            (project / "kits.lock").write_text("version: 1\nkits: {}\n")
            (project / "agents/deepwork.md").symlink_to(project / "kits.lock")
            with self.assertRaisesRegex(ValueError, "symlinks"):
                MODULE.kit_assets(project, root / "snapshot")

    def test_kit_asset_export_rejects_other_non_markdown_files(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            project = root / "project"
            (project / ".iii/registry-skills/harness").mkdir(parents=True)
            (project / "kits.lock").write_text("version: 1\nkits: {}\n")
            (project / ".iii/registry-skills/harness/unexpected.json").write_text("{}")
            with self.assertRaisesRegex(ValueError, "Markdown files or native skill markers"):
                MODULE.kit_assets(project, root / "snapshot")

    def test_kit_restore_rejects_symlink_destinations_and_parents(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source_project = root / "source-project"
            (source_project / "agents").mkdir(parents=True)
            (source_project / "kits.lock").write_text("version: 1\nkits: {}\n")
            (source_project / "agents/deepwork.md").write_text("deepwork profile")
            snapshot = root / "snapshot"
            manifest = MODULE.kit_assets(source_project, snapshot)
            contract = campaign_contract()
            contract["runtime"]["kits"] = {
                "requested": ["iii/deepwork@0.4.3"], "lock": {"version": 1, "kits": {}},
                "lock_sha256": manifest["lock_sha256"], "assets": manifest["files"],
            }
            outside = root / "outside"
            outside.mkdir()
            sentinel = outside / "sentinel"
            sentinel.write_text("untouched")

            file_link = root / "file-link"
            (file_link / "agents").mkdir(parents=True)
            (file_link / "agents/deepwork.md").symlink_to(sentinel)
            with self.assertRaisesRegex(ValueError, "regular file"):
                MODULE.restore_kit_assets(contract, snapshot, file_link)

            parent_link = root / "parent-link"
            parent_link.mkdir()
            (parent_link / "agents").symlink_to(outside, target_is_directory=True)
            with self.assertRaisesRegex(ValueError, "unsafe parent"):
                MODULE.restore_kit_assets(contract, snapshot, parent_link)
            self.assertEqual(sentinel.read_text(), "untouched")


if __name__ == "__main__":
    unittest.main()
