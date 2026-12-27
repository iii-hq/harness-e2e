#!/usr/bin/env python3
"""Validate and materialize the exact-stack campaign contract.

`prepare_execution.py` writes one contract per campaign: the suite's groups,
the model, the iii release and the stack Compose assembled once, with its
lock. This tool turns a contract into what one group runs — its Compose
project, its run request, its evidence — and nothing is verified twice:
unknown fields are ignored so either side can add one and ship alone.
"""

from __future__ import annotations

import argparse
import base64
import copy
import hashlib
import json
import os
import re
import shlex
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any


CONTRACT_SCHEMA = "rc-e2e/v2"
SHA256 = re.compile(r"^sha256:[0-9a-f]{64}$")
EXECUTION_KINDS = {
    "harness_turn",
    "scripted_dialogue",
    "composite_flow",
    "adaptive_flow",
}
#: The application under test. Its package graph is the stack being measured.
APPLICATION = "harness"
#: The runner that executes the scenarios inside that stack.
RUNNER = "harness-e2e"
#: The worker that runs the subject's commands and reads and writes its files.
SUBJECT_SHELL = "ide"
#: What a declaration means when it does not name a version.
DEFAULT_SELECTOR = "latest"
# The `database` package's own default for its `primary` database.
DATABASE_PRIMARY_URL = "sqlite:./data/iii.db"
#: The stack an execution runs on when it names none.
DEFAULT_STACK = Path(__file__).resolve().parents[1] / "stacks" / "default.yaml"
#: Stack keys the executor reads; the rest of a stack is the Compose project.
EXECUTOR_KEYS = ("iii", "template", "kits", "agent_profile", "withhold_credentials")
#: The key each provider reads, and the other credentials workers read.
CREDENTIAL_CATALOG = Path(__file__).resolve().parents[1] / "config" / "provider-credentials.json"
#: A credential is an environment variable.
CREDENTIAL_NAME = re.compile(r"^[A-Z][A-Z0-9_]*$")
#: Taken from a phase's own environment when set, as groups always were.
ENVIRONMENT_CREDENTIALS = ("DEEPSEEK_API_KEY", "ZAI_API_KEY", "TYPESAFE_API_KEY")
#: Shorter values are not looked for in evidence: they would match anywhere
#: and break the JSON they sit in.
REDACTION_MIN_LENGTH = 8
#: What the launcher captures from the processes it starts, and the whole
#: tree of a group's attempt that failed before any run started, below a
#: bundle's root: nothing hashes them, so a credential found there is
#: replaced. Every other file is bound by a digest (the runner's references,
#: the aggregator's campaign bundle, Release Control's checks) and is never
#: rewritten.
REWRITABLE_ROOTS = ("logs", "attempts")
#: How much of the message iii answered a failure record keeps: the cause,
#: not a log. The whole stderr stays in the group's logs.
FAILURE_MESSAGE_LIMIT = 300
#: Where `iii trigger` prints what the engine or a worker answered when a
#: call fails: `Error: {"code": ..., "message": ...}`, or plain text.
III_ERROR = re.compile(r"^Error: ", re.MULTILINE)
#: The providers that sign in with a subscription login rather than a key:
#: the variable a group receives its access token in (never a refresh or id
#: token), the one that tells the provider where its login is, and the file
#: it reads there.
SUBSCRIPTION_LOGINS = {
    "openai-codex": ("CODEX_ACCESS_TOKEN", "CODEX_HOME", "auth.json"),
    "claude-code": ("CLAUDE_CODE_ACCESS_TOKEN", "CLAUDE_CONFIG_DIR", ".credentials.json"),
}
#: The ChatGPT account id claim of a Codex access token.
CODEX_AUTH_CLAIM = "https://api.openai.com/auth"


def load_yaml(text: str) -> Any:
    """YAML the way Compose reads it (1.2 core schema).

    PyYAML resolves YAML 1.1: `on`, `no` and `yes` become booleans, an
    unquoted date a datetime, `010` the octal 8 and `1:30` the sexagesimal
    90, which then reach Compose as something the author did not write (or
    do not serialize at all). Here only `true`/`false` are booleans, a date
    stays text, and integers are 1.2's: decimal, `0o` octal, `0x` hex.
    Writing back with `yaml.safe_dump` quotes the strings 1.1 would misread,
    which 1.2 reads as strings too.
    """
    import yaml

    class Loader(yaml.SafeLoader):
        pass

    replaced = {"tag:yaml.org,2002:bool", "tag:yaml.org,2002:timestamp", "tag:yaml.org,2002:int"}
    Loader.yaml_implicit_resolvers = {
        first: [(tag, pattern) for tag, pattern in resolvers if tag not in replaced]
        for first, resolvers in yaml.SafeLoader.yaml_implicit_resolvers.items()
    }
    Loader.add_implicit_resolver(
        "tag:yaml.org,2002:bool", re.compile(r"^(?:true|True|TRUE|false|False|FALSE)$"), list("tTfF")
    )
    Loader.add_implicit_resolver(
        "tag:yaml.org,2002:int", re.compile(r"^(?:[-+]?[0-9]+|0o[0-7]+|0x[0-9a-fA-F]+)$"), list("-+0123456789")
    )

    def integer(loader: Any, node: Any) -> int:
        value = loader.construct_scalar(node)
        if value.startswith(("0o", "0x")):
            return int(value[2:], 8 if value[1] == "o" else 16)
        return int(value, 10)

    Loader.add_constructor("tag:yaml.org,2002:int", integer)
    return yaml.load(text, Loader=Loader)


def worker_name(source: str) -> str:
    """The name a package is known by, whatever registry host its reference
    names: Compose records `package://api.workers.iii.dev/<name>` as readily
    as `package://<name>`."""
    return str(source).removeprefix("package://").rsplit("/", 1)[-1]


# Workers the executor adds for the tests that need them, and for no other:
# Canvas where a visual worker is built, and the Console (`ade`) where a test
# drives a page injected into it. The Harness is headless and brings neither.
# shortcut: added at `latest`, so a stack that pins a Harness whose graph
# resolves `ade` to another version is refused by Compose; declare `ade` in
# that stack at the version its Harness brings.
TEST_WORKERS = {
    "canvas": {"form_flow_build", "state_machine_canvas_build"},
    "ade": {"chess_engine_build", "form_flow_build", "state_machine_canvas_build", "onboarding_tour"},
}
# shortcut: Canvas at its last whiteboard release, which the two tests are
# built on: 1.0.0 is another product, with no `canvas::validate` (MOT-6305).
# Drop the entry when the tests are rebuilt for it.
TEST_WORKER_VERSIONS = {"canvas": "0.2.6"}


def declared_base() -> dict[str, Any]:
    """The Compose project of the default stack."""
    stack = load_yaml(DEFAULT_STACK.read_text())
    return {key: value for key, value in stack.items() if key not in EXECUTOR_KEYS}


def credential_catalog() -> tuple[dict[str, str], set[str]]:
    """The key each provider reads, and every name the catalog knows: a
    subscription login's access token too, which a group job may carry."""
    catalog = json.loads(CREDENTIAL_CATALOG.read_text())
    subscriptions = set(catalog.get("subscriptions", {}).values())
    return catalog["providers"], set(catalog["providers"].values()) | set(catalog["others"]) | subscriptions


def usable_credential(name: Any, value: Any) -> bool:
    """A named, non-empty, one-line value: what an env file can carry."""
    return (
        isinstance(name, str) and CREDENTIAL_NAME.fullmatch(name) is not None
        and isinstance(value, str) and value != "" and "\n" not in value and "\r" not in value
    )


def read_env_file(path: Path) -> dict[str, str]:
    """`NAME=value` lines, as `docker run --env-file` reads them."""
    values = {}
    for line in path.read_text().splitlines():
        name, separator, value = line.lstrip().partition("=")
        if separator and usable_credential(name, value):
            values[name] = value
    return values


def received_credentials(environ: Any, env_file: Path | None = None) -> dict[str, str]:
    """The credentials a phase received, and nothing else of its environment:
    the variables HARNESS_E2E_CREDENTIALS names (the env file
    run_in_image.sh passed the container), the three groups always took from
    their environment, and the entries of `env_file` when it exists."""
    names = set(environ.get("HARNESS_E2E_CREDENTIALS", "").split()) | set(ENVIRONMENT_CREDENTIALS)
    values = {name: environ[name] for name in sorted(names) if usable_credential(name, environ.get(name))}
    if env_file is not None and env_file.is_file():
        values.update(read_env_file(env_file))
    return values


def launcher_credentials(environ: Any) -> dict[str, str]:
    """What the group received once the launcher runs without it in its
    environment: the private file it handed itself (HARNESS_E2E_CREDENTIALS_FILE)."""
    handoff = environ.get("HARNESS_E2E_CREDENTIALS_FILE")
    return received_credentials(environ, Path(handoff) if handoff else None)


def catalog_credentials(environ: Any) -> dict[str, str]:
    """The catalog's names that `environ` sets, and nothing else of it: a
    workflow step names exactly those secrets, never `toJSON(secrets)`,
    which holds a run for approval and hands the step every other secret."""
    _, known = credential_catalog()
    return {name: environ[name] for name in sorted(known) if usable_credential(name, environ.get(name))}


def withheld_credentials(contract: dict[str, Any]) -> set[str]:
    """The credentials the stack asks to run without (`withhold_credentials`),
    whatever the group received: a worker that finds a key may use it."""
    names = contract["runtime"].get("withheld_credentials", [])
    if (not isinstance(names, list) or not all(isinstance(name, str) and CREDENTIAL_NAME.fullmatch(name) for name in names)
            or len(names) != len(set(names))):
        raise ValueError("runtime.withheld_credentials must be a unique array of credential names")
    return set(names)


def write_private(path: Path, values: dict[str, str]) -> None:
    """An env file only its owner reads (mode 600), whatever was there."""
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    os.fchmod(descriptor, 0o600)
    with os.fdopen(descriptor, "w") as file:
        file.write("".join(f"{name}={value}\n" for name, value in sorted(values.items())))


def package_identity(contract: dict[str, Any]) -> Any:
    """The package a container runs: its `package://` name, or for a
    path:// worker the stack built from a commit, the package it was built
    from (`runtime.commits`), whatever the container is called."""
    runtime = contract.get("runtime") or {}
    assembled = (runtime.get("compose") or {}).get("containers") or {}
    built = {assembled[name]["worker"]: pin["worker"]
             for name, pin in (runtime.get("commits") or {}).items() if name in assembled}

    def package_of(container: dict[str, Any]) -> str | None:
        source = str(container.get("worker", ""))
        return worker_name(source) if source.startswith("package://") else built.get(source)

    return package_of


def scope_credentials(containers: dict[str, Any], env_file: str, package_of: Any) -> list[str]:
    """No container gets a credential in its environment or an env file, the
    runner and a template's `./.env` included: every process of the
    subject's user can read both. The stack's `secrets` vault holds the keys
    the group received (`env_file`), and by the package the contract says each
    container runs (`package_identity`) the router gets a `secret://`
    reference for each provider the stack runs, judge-typesafe one for its
    key; a provider takes its key from the router. `secrets` keeps its master
    key beside `env_file` and imports from it, outside the project.
    Returns the containers whose entry changed."""
    providers, _ = credential_catalog()
    received = read_env_file(Path(env_file))
    workers = {name: package_of(container) or "" for name, container in containers.items()}
    present = {worker.removeprefix("provider-") for worker in workers.values() if worker.startswith("provider-")}
    routed = {provider: key for provider, key in providers.items() if provider in present and key in received}
    before = copy.deepcopy(containers)
    for name, container in containers.items():
        container.pop("env_file", None)
        if workers[name] == "llm-router":
            for provider, key in routed.items():
                slices = container.setdefault("config_override", {}).setdefault("providers", {})
                slices.setdefault(provider, {})["api_key"] = f"secret://{key}"
        elif workers[name] == "judge-typesafe" and "TYPESAFE_API_KEY" in received:
            container.setdefault("config_override", {})["api_key"] = "secret://TYPESAFE_API_KEY"
    if references(containers):
        for name, container in containers.items():
            if workers[name] == "secrets":
                container.setdefault("config_override", {}).update(
                    key_file=str(Path(env_file).with_name("vault.key")), env_file=env_file)
    return [name for name, container in containers.items() if container != before[name]]


def references(containers: dict[str, Any]) -> dict[str, list[str]]:
    """Each vault secret a container's configuration names (`secret://NAME`),
    and the containers that name it: the consumers the engine knows them by."""
    named: dict[str, set[str]] = {}
    for name, container in containers.items():
        for secret in re.findall(r'"secret://([A-Za-z_][A-Za-z0-9_.-]*)"', json.dumps(container.get("config_override"))):
            named.setdefault(secret, set()).add(name)
    return {secret: sorted(names) for secret, names in sorted(named.items())}


def vault_grants(containers: dict[str, Any], package_of: Any, received: Any) -> dict[str, list[str]]:
    """What the launcher imports into the stack's vault: each referenced
    secret and who may resolve it. A reference no vault answers would leave
    its consumer keyless, so a stack without a `secrets` worker is refused;
    so is a provider the group has a key (`received`, names) for and no
    router to hand it over."""
    providers, _ = credential_catalog()
    workers = {package_of(container) for container in containers.values()}
    unrouted = sorted(key for provider, key in providers.items()
                      if f"provider-{provider}" in workers and key in received)
    if unrouted and "llm-router" not in workers:
        raise ValueError(f"the stack runs a provider and no llm-router to hand {', '.join(unrouted)} over")
    grants = references(containers)
    if grants and "secrets" not in workers:
        raise ValueError(f"the stack has no secrets worker to hold {', '.join(grants)}; "
                         "a group with provider keys needs one")
    return grants


def readable_credential_copies(
    values: dict[str, str], roots: list[Path], accepted: list[Path], proc: Path = Path("/proc"),
) -> dict[str, Any]:
    """Where a value the group received can be read as this user right now:
    the environment and command line of every process it may open, and every
    regular file under `roots` (installed packages aside), raw or JSON-escaped.
    A subscription token under `accepted` (the login its provider must read)
    is listed apart; any other key there is found.
    Says where and which name, never the value. It is a check for readable
    copies, not proof of isolation: the stack's own functions still hand a
    key to a subject that asks for one on purpose."""
    looked_for = {name: [form.encode() for form in credential_forms(value)]
                  for name, value in values.items() if len(value) >= REDACTION_MIN_LENGTH}
    found: list[dict[str, str]] = []
    kept: list[dict[str, str]] = []
    scanned = {"processes": 0, "files": 0}
    tokens = set(json.loads(CREDENTIAL_CATALOG.read_text()).get("subscriptions", {}).values())

    def look(where: Path, into: list[dict[str, str]]) -> bool:
        try:
            payload = where.read_bytes()
        except OSError:
            return False
        into.extend({"where": str(where), "name": name}
                    for name, forms in looked_for.items() if any(form in payload for form in forms))
        return True

    for process in sorted((path for path in proc.iterdir() if path.name.isdigit()), key=lambda path: int(path.name)):
        scanned["processes"] += look(process / "environ", found)
        # Any process may read a command line, root's and non-dumpable ones included.
        look(process / "cmdline", found)
    if not scanned["processes"]:
        raise ValueError(f"could read no process environment under {proc}: nothing was checked")
    for root in roots:
        for folder, directories, files in os.walk(root):
            if Path(folder) == root / "compose-state":
                directories[:] = [name for name in directories if name != "packages"]
            for file in sorted(files):
                path = Path(folder) / file
                if path.is_file() and not path.is_symlink():
                    hits: list[dict[str, str]] = []
                    scanned["files"] += look(path, hits)
                    login = any(path.is_relative_to(a) for a in accepted)
                    for hit in hits:
                        (kept if login and hit["name"] in tokens else found).append(hit)
    return {
        "check": "readable copies of a received credential in process environments, command lines and files; "
                 "not proof of isolation",
        "scanned": scanned,
        "checked": sorted(looked_for),
        "too_short": sorted(values.keys() - looked_for.keys()),
        "found": found,
        "accepted": kept,
    }


def compose_added(text: str) -> set[str]:
    """The containers `compose::add` wrote into a compose file: Compose marks
    each one it adds from a graph, and never one a stack or template declares."""
    return {key for _, key in re.findall(r"^( +)# added by compose::add\n\1([\w.-]+):", text, re.M)}


def quiet_browser(containers: dict[str, Any], names: set[str]) -> list[str]:
    """Turn browser's prompt guidance off in the named containers running it.

    browser 0.3 observes harness::hook::on-pre-generate while
    `scrapling.inject_guidance` is on (its default) and appends its scraping
    guidance to every agent's system prompt. The runner brings it, so the
    subject must not read it; callers name only that one, never a browser the
    stack or template declares. Returns the containers it changed."""
    changed = []
    for name, container in containers.items():
        if name not in names or worker_name(str(container.get("worker", ""))) != "browser":
            continue
        override = container["config_override"] = container.get("config_override") or {}
        # browser reads its config flat or under a `browser:` wrapper.
        if isinstance(override.get("browser"), dict):
            override = override["browser"]
        scrapling = override["scrapling"] = override.get("scrapling") or {}
        if scrapling.get("inject_guidance") is not False:
            scrapling["inject_guidance"] = False
            changed.append(name)
    return changed


def credential_forms(value: str) -> list[str]:
    """A value as written and as JSON escapes it, longest first."""
    forms = {value, json.dumps(value)[1:-1], json.dumps(value, ensure_ascii=False)[1:-1]}
    return sorted(forms, key=len, reverse=True)


def redact_text(text: str, credentials: dict[str, str]) -> str:
    """`text` with each credential long enough to look for, as written and as
    JSON escapes it, replaced by `[redacted:NAME]`."""
    scanned = [(name, value) for name, value in credentials.items() if len(value) >= REDACTION_MIN_LENGTH]
    # Longest first: a value that holds another is replaced whole.
    for name, value in sorted(scanned, key=lambda item: (-len(item[1]), item[0])):
        for form in credential_forms(value):
            text = text.replace(form, f"[redacted:{name}]")
    return text


def redact_tree(
    root: Path, paths: list[str], credentials: dict[str, str],
) -> tuple[dict[str, Any], dict[str, list[str]]]:
    """Look for each credential's value in the files at `paths`. Found in the
    launcher's logs, it is replaced by `[redacted:NAME]`; found anywhere else,
    the file is bound by a digest and never rewritten: it is returned, with
    the names found in it, for packaging to withhold. Says how often per
    name, never the value."""
    scanned = {name: value for name, value in credentials.items() if len(value) >= REDACTION_MIN_LENGTH}
    # Longest first: a value that holds another is replaced whole.
    ordered = sorted(scanned.items(), key=lambda item: (-len(item[1]), item[0]))
    hits = dict.fromkeys(sorted(scanned), 0)
    rewrites: dict[Path, bytes] = {}
    bound: dict[str, list[str]] = {}
    for relative in paths:
        path = root / relative
        payload = original = path.read_bytes()
        found = set()
        for name, value in ordered:
            for form in credential_forms(value):
                count = payload.count(form.encode())
                if count:
                    hits[name] += count
                    found.add(name)
                    payload = payload.replace(form.encode(), f"[redacted:{name}]".encode())
        if payload == original:
            continue
        if Path(relative).parts[0] in REWRITABLE_ROOTS:
            rewrites[path] = payload
        else:
            bound[relative] = sorted(found)
    for path, payload in rewrites.items():
        path.write_bytes(payload)
    return {
        "credentials": hits,
        "files": sorted(path.relative_to(root).as_posix() for path in rewrites),
        "too_short": sorted(set(credentials) - set(scanned)),
    }, bound


def load_object(path: Path, label: str) -> dict[str, Any]:
    value = json.loads(path.read_text())
    if not isinstance(value, dict):
        raise ValueError(f"{label} must be a JSON object")
    return value


def canonical(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), sort_keys=True)


def canonical_sha256(value: Any) -> str:
    return f"sha256:{hashlib.sha256(canonical(value).encode()).hexdigest()}"


def require_keys(value: Any, required: set[str], label: str) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise ValueError(f"{label} must be an object")
    missing = sorted(required - set(value))
    if missing:
        raise ValueError(f"{label} is missing fields: {', '.join(missing)}")
    return value


def require_text(value: Any, label: str) -> str:
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"{label} must be a non-empty string")
    return value


def require_digest(value: Any, label: str) -> str:
    value = require_text(value, label)
    if not SHA256.fullmatch(value):
        raise ValueError(f"{label} must be sha256:<64 lowercase hex>")
    return value


def require_positive_integer(value: Any, label: str) -> int:
    if not isinstance(value, int) or isinstance(value, bool) or value < 1:
        raise ValueError(f"{label} must be a positive integer")
    return value


def require_nonnegative_integer(value: Any, label: str) -> int:
    if not isinstance(value, int) or isinstance(value, bool) or value < 0:
        raise ValueError(f"{label} must be a non-negative integer")
    return value


def validate_identity(suite: dict[str, Any], role: str) -> None:
    identity = require_keys(suite.get(role), {"provider", "model"}, f"suite.{role}")
    require_text(identity.get("provider"), f"suite.{role}.provider")
    require_text(identity.get("model"), f"suite.{role}.model")


def validate_suite(suite: Any) -> dict[str, Any]:
    """Shape of what Release Control asked for.

    Execution policy — run bounds, retry rules per kind, canonical fault
    profiles — is enforced once, by the campaign aggregator that consumes the
    manifest this contract materializes.
    """
    require_keys(
        suite,
        {"id", "label", "lane", "seed", "subject", "groups"},
        "suite",
    )
    suite_id = require_text(suite.get("id"), "suite.id")
    if not re.fullmatch(r"[a-z][a-z0-9-]{0,63}", suite_id):
        raise ValueError("suite.id must be kebab-case")
    require_text(suite.get("label"), "suite.label")
    require_text(suite.get("lane"), "suite.lane")
    if suite.get("seed") is not None:
        require_positive_integer(suite.get("seed"), "suite.seed")
    validate_identity(suite, "subject")
    if suite.get("agent_profile") is not None:
        require_text(suite["agent_profile"], "suite.agent_profile")

    groups = suite.get("groups")
    if not isinstance(groups, list) or not groups:
        raise ValueError("suite.groups must be a non-empty array")
    seen: set[str] = set()
    for index, group in enumerate(groups):
        label = f"suite.groups[{index}]"
        group = require_keys(
            group,
            {"id", "execution_kind", "runs", "technical_retries"},
            label,
        )
        group_id = require_text(group.get("id"), f"{label}.id")
        if not re.fullmatch(r"[a-z][a-z0-9-]{0,63}", group_id) or group_id in seen:
            raise ValueError("suite group ids must be unique kebab-case values")
        seen.add(group_id)
        kind = require_text(group.get("execution_kind"), f"{label}.execution_kind")
        if kind not in EXECUTION_KINDS:
            raise ValueError(f"{label}.execution_kind is unsupported")
        require_positive_integer(group.get("runs"), f"{label}.runs")
        require_nonnegative_integer(group.get("technical_retries"), f"{label}.technical_retries")
        scenarios = group.get("scenarios")
        if not isinstance(scenarios, list) or not scenarios or len(set(scenarios)) != len(scenarios):
            raise ValueError(f"{label}.scenarios must be a non-empty unique array")
        for scenario in scenarios:
            require_text(scenario, f"{label}.scenarios[]")
    # Generated tests, run as spec_1..spec_4: the runner validates each one.
    specs = suite.get("specs")
    if specs is not None and (
        not isinstance(specs, list) or not 1 <= len(specs) <= 4
        or not all(isinstance(spec, dict) for spec in specs)
    ):
        raise ValueError("suite.specs must be an array of one to four objects")
    return suite


def validate_contract(contract: dict[str, Any]) -> dict[str, Any]:
    require_keys(
        contract,
        {
            "schema",
            "campaign_id",
            "execution_id",
            "attempt",
            "idempotency_key",
            "runtime",
            "security",
            "suite",
        },
        "contract",
    )
    # How a run is named and attributed is the dispatcher's business. These
    # fields are carried and displayed, so the executor asks that they be
    # present and legible, not that they match a particular spelling.
    require_text(contract.get("schema"), "schema")
    require_text(contract.get("campaign_id"), "campaign_id")
    require_text(contract.get("execution_id"), "execution_id")
    require_positive_integer(contract.get("attempt"), "attempt")
    require_text(contract.get("idempotency_key"), "idempotency_key")

    cli = require_keys(
        require_keys(contract.get("runtime"), {"cli"}, "runtime").get("cli"),
        {"version", "target", "asset", "sha256"},
        "runtime.cli",
    )
    require_text(cli.get("version"), "runtime.cli.version")
    require_text(cli.get("target"), "runtime.cli.target")
    asset = require_text(cli.get("asset"), "runtime.cli.asset")
    if not asset.startswith("iii-") or asset.startswith("iii-" + "worker"):
        raise ValueError("runtime.cli.asset must name the iii CLI archive")
    # The download is checked against it: integrity, not preference.
    require_digest(cli.get("sha256"), "runtime.cli.sha256")
    for index, companion in enumerate(cli.get("companions") or []):
        label = f"runtime.cli.companions[{index}]"
        require_keys(companion, {"asset", "sha256"}, label)
        # Downloaded from the CLI's release and unpacked beside it.
        if not re.fullmatch(r"iii-[a-z0-9_.-]+\.tar\.gz", str(companion["asset"])):
            raise ValueError(f"{label}.asset must name an archive of the iii release")
        require_digest(companion["sha256"], f"{label}.sha256")
    template = contract["runtime"].get("template")
    if template is not None:
        require_keys(template, {"id", "revision"}, "runtime.template")
        require_text(template["id"], "runtime.template.id")
        require_text(template["revision"], "runtime.template.revision")
    kits = contract["runtime"].get("kits")
    if kits is not None:
        requested = kits.get("requested") if isinstance(kits, dict) else None
        if not isinstance(requested, list) or not requested or len(requested) != len(set(requested)):
            raise ValueError("runtime.kits.requested must be a non-empty unique array")
        for kit in requested:
            if not isinstance(kit, str) or not re.fullmatch(
                r"[A-Za-z0-9][A-Za-z0-9._-]*/[A-Za-z0-9][A-Za-z0-9._-]*(?:@\S+)?|path:/\S+|commit:[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}", kit
            ):
                raise ValueError("runtime.kits.requested entries must be <author>/<kit>[@version|tag|range], "
                                 "path:<directory> or commit:<owner>/<repository>/<folder>@<sha>")
            if kit.startswith("commit:") and any(part in ("", ".", "..")
                                                 for part in kit[len("commit:"):].rpartition("@")[0].split("/")):
                raise ValueError(f"runtime.kits.requested entry {kit} has an empty, . or .. segment")
        assets = kits.get("assets")
        if assets is not None:
            require_digest(kits.get("lock_sha256"), "runtime.kits.lock_sha256")
            if not isinstance(kits.get("lock"), dict) or not isinstance(assets, list):
                raise ValueError("runtime.kits lock and assets must be frozen objects")
            for index, item in enumerate(assets):
                require_keys(item, {"path", "sha256"}, f"runtime.kits.assets[{index}]")
                require_text(item["path"], f"runtime.kits.assets[{index}].path")
                require_digest(item["sha256"], f"runtime.kits.assets[{index}].sha256")

    withheld_credentials(contract)

    security = require_keys(contract.get("security"), {"oidc_audience"}, "security")
    audience = require_text(security.get("oidc_audience"), "security.oidc_audience")
    if not re.fullmatch(r"[A-Za-z0-9._:/-]+", audience):
        raise ValueError("security.oidc_audience contains unsupported characters")

    validate_suite(contract.get("suite"))
    return contract


def campaign_manifest(contract: dict[str, Any]) -> dict[str, Any]:
    """The suite, in the shape the campaign aggregator consumes."""
    suite = contract["suite"]
    groups = []
    for group in suite["groups"]:
        materialized = {
            "id": group["id"],
            "execution_kind": group["execution_kind"],
            "runs": group["runs"],
            "technical_retries": group["technical_retries"],
        }
        materialized["scenarios"] = group["scenarios"]
        groups.append(materialized)
    return {
        "kind": "harness-e2e-campaign",
        "campaign_id": suite["id"],
        "lane": suite["lane"],
        "failure_policy": "advisory",
        "groups": groups,
    }


def observed_versions(workers_payload: dict[str, Any], namespace: str | None = None) -> dict[str, str]:
    """What the engine reports it installed, by short worker name."""
    rows = workers_payload.get("workers")
    versions: dict[str, str] = {}
    for row in rows if isinstance(rows, list) else []:
        if not isinstance(row, dict) or row.get("namespace") not in (None, namespace):
            continue
        name, version = row.get("name"), row.get("version")
        if isinstance(name, str) and isinstance(version, str):
            versions[name.rsplit("/", 1)[-1]] = version
    return dict(sorted(versions.items()))


def materialize_request(
    contract: dict[str, Any], catalog: dict[str, Any], group_id: str | None = None,
    installed: dict[str, str] | None = None,
) -> dict[str, Any]:
    runner = require_keys(catalog.get("runner"), {"name", "version", "revision"}, "catalog.runner")
    catalog_sha256 = require_digest(catalog.get("catalog_sha256"), "catalog.catalog_sha256")
    descriptors = catalog.get("scenarios")
    if not isinstance(descriptors, list):
        raise ValueError("scenario catalog scenarios must be a list")
    by_id = {
        item["scenario_id"]: item
        for item in descriptors
        if isinstance(item, dict) and isinstance(item.get("scenario_id"), str)
    }

    suite = contract["suite"]
    group = next((item for item in suite["groups"] if item["id"] == group_id), None)
    if group is None:
        raise ValueError("a valid campaign group id is required")
    selected_cases: list[dict[str, Any]] = []
    for scenario_id in group["scenarios"]:
        descriptor = by_id.get(scenario_id)
        if descriptor is None:
            raise ValueError(f"{runner['name']}@{runner['version']} has no scenario {scenario_id}")
        selected_cases.append(
            {
                "scenario_id": scenario_id,
                "behavior_sha256": require_digest(
                    descriptor.get("behavior_sha256"), f"{scenario_id}.behavior_sha256"
                ),
                "case_id": require_text(descriptor.get("case_id"), f"{scenario_id}.case_id"),
                "seed": require_nonnegative_integer(descriptor.get("seed"), f"{scenario_id}.seed"),
                "inputs_sha256": require_digest(descriptor.get("inputs_sha256"), f"{scenario_id}.inputs_sha256"),
                "contract_sha256": require_digest(descriptor.get("contract_sha256"), f"{scenario_id}.contract_sha256"),
            }
        )

    request = {
        "label": f"{suite['label']} · {group['id']}",
        "lane": suite["lane"],
        "model": suite["subject"]["model"],
        "provider": suite["subject"]["provider"],
        "scenarios": group["scenarios"],
        "runs": group["runs"],
        "seed": suite["seed"],
        "rotating_seeds": [],
        "technical_retries": group["technical_retries"],
        "progress_interval_seconds": suite.get("progress_interval_seconds", 15),
        "run_contract": {
            "mode": {"environment": "demonstration", "decision": "observe_only"},
            # The declaration carries a selector, so the versions here are the
            # ones the engine installed, read back before the run starts.
            "target": {
                "application": APPLICATION,
                "version": (installed or {}).get(APPLICATION, DEFAULT_SELECTOR),
                "stack": {
                    "mode": "registry",
                    "stack_versions": installed or {},
                    "stack_lock_digest": canonical_sha256(installed or {}),
                },
            },
            # The plan is this contract: what Release Control froze and sent.
            "plan": {
                "id": contract["execution_id"],
                "revision": str(contract["attempt"]),
                "sha256": canonical_sha256(contract),
                "catalog_sha256": catalog_sha256,
            },
            "runner": runner,
            "attempt": contract["attempt"],
            "selected_cases": selected_cases,
            "correlation": {
                "system": "release-control",
                "deployment_id": contract["campaign_id"],
                "operation_id": contract["campaign_id"],
            },
        },
    }
    if suite.get("agent_profile") is not None:
        request["agent"] = suite["agent_profile"]
    if suite.get("specs"):
        request["specs"] = suite["specs"]
    # The runner keys admission on the fully materialized request, including the
    # cases and their fingerprints — those only exist after scenarios-list, so
    # the dispatch key cannot be reused. Deterministic for transport retries.
    request["idempotency_key"] = observation_idempotency_key(request)
    return request


def observation_idempotency_key(request: dict[str, Any]) -> str:
    intent = {
        key: request[key]
        for key in (
            "run_contract",
            "lane",
            "model",
            "provider",
            "scenarios",
            "runs",
            "seed",
            "rotating_seeds",
            "technical_retries",
        )
    }
    if request.get("agent") is not None:
        intent["agent"] = request["agent"]
    if request.get("specs"):
        intent["specs"] = request["specs"]
    return f"rc:e2e:{canonical_sha256(intent).removeprefix('sha256:')}"


def assignments(values: list[str], label: str) -> dict[str, str]:
    result: dict[str, str] = {}
    for value in values:
        key, separator, resolved = value.partition("=")
        if not separator or not key or key in result:
            raise ValueError(f"{label} values must be unique KEY=VALUE assignments")
        result[key] = resolved
    return result


def declared_workers(compose_path: Path) -> dict[str, str]:
    """The workers a compose project declares, with the selector each carries."""
    project = load_yaml(compose_path.read_text())
    if not isinstance(project, dict):
        raise ValueError("compose project must be an object")
    declared: dict[str, str] = {}
    for container in (project.get("containers") or {}).values():
        source = str(container.get("worker", ""))
        if source.startswith("package://"):
            # Compose rewrites a declaration with the registry host it resolved
            # against, so workers are compared by the name they are known by.
            declared[worker_name(source)] = str(container.get("version", DEFAULT_SELECTOR))
    return dict(sorted(declared.items()))


def project_roots(compose_path: Path) -> list[str]:
    return [f"{worker}@{selector}" for worker, selector in declared_workers(compose_path).items()]


def project_dependencies(compose_path: Path) -> list[str]:
    """The package workers another declared container starts after: the
    dependencies a stack pins itself, which `compose::add` keeps only unasked."""
    containers = load_yaml(compose_path.read_text()).get("containers") or {}
    after = {name for container in containers.values() for name in container.get("start_after") or []}
    return sorted(
        worker_name(containers[name]["worker"]) for name in after
        if str((containers.get(name) or {}).get("worker", "")).startswith("package://")
    )


def locked_registry_workers(lock_path: Path) -> list[dict[str, str]]:
    """Exact registry versions in a Compose lock, one per worker package."""
    lock = require_keys(load_yaml(lock_path.read_text()), {"containers"}, "worker lock")
    containers = lock.get("containers")
    if not isinstance(containers, dict):
        raise ValueError("worker lock containers must be an object")
    workers: dict[str, str] = {}
    for entry in containers.values():
        if not isinstance(entry, dict) or not str(entry.get("worker", "")).startswith("package://"):
            continue
        resolved = entry.get("resolved")
        if not isinstance(resolved, dict):
            raise ValueError("registry worker lock entries must have resolved metadata")
        name = require_text(resolved.get("name"), "resolved worker name")
        version = require_text(resolved.get("version"), f"resolved worker {name} version")
        if name in workers and workers[name] != version:
            raise ValueError(f"worker lock resolves {name} at multiple versions")
        workers[name] = version
    return [{"worker": name, "version": version} for name, version in sorted(workers.items())]


def project_engine_config(project: dict[str, Any], port: int) -> dict[str, Any]:
    workers = [{"name": "iii" + "-worker-manager", "config": {"host": "127.0.0.1", "port": port}}]
    workers.extend({"name": name, "config": config}
                   for name, config in project.get("engine", {}).get("workers", {}).items())
    return {"workers": workers}


def merged(base: dict[str, Any], over: dict[str, Any]) -> dict[str, Any]:
    """`over` on top of `base`, mappings key by key, anything else replaced."""
    result = dict(base)
    for key, value in over.items():
        both = isinstance(value, dict) and isinstance(result.get(key), dict)
        result[key] = merged(result[key], value) if both else value
    return result


def built_versions(versions: dict[str, str], contract: dict[str, Any]) -> dict[str, str]:
    """`versions` with each worker built from a commit named `@<sha7>`: what
    it reports is its Cargo version, which a release series must not take
    for a release."""
    pins = ((contract.get("runtime") or {}).get("commits") or {}).values()
    return dict(sorted({**versions, **{pin["worker"]: f"@{pin['commit'][:7]}" for pin in pins}}.items()))


def scoped_config_name(namespace: str, name: str) -> str:
    """A configuration id both Compose and the engine accept.

    `<namespace>-<name>` when it fits their 64-character limit; otherwise the
    readable prefix with a stable digest, because Compose refuses to generate
    a truncated name and the engine refuses a longer id.
    """
    candidate = f"{namespace}-{name}"
    if len(candidate) <= 64:
        return candidate
    digest = hashlib.sha256(candidate.encode()).hexdigest()[:8]
    return f"{candidate[:55].rstrip('-')}-{digest}"


def directory_profile_config(profile_root: Path) -> dict[str, Any]:
    if not profile_root.is_absolute():
        raise ValueError("profile root must be absolute")
    return {
        "auto_download": False,
        "skills_folder": str(profile_root / ".iii/registry-skills"),
        "local_skills_folder": str(profile_root / "skills"),
        "agents_folder": str(profile_root / "agents"),
        "global_agents_folder": str(profile_root / ".iii/empty/agents"),
        "agents_skills_folder": str(profile_root / ".agents/skills"),
        "global_agents_skills_folder": str(profile_root / ".iii/empty/skills"),
    }


def configure_directory_profile_root(manifest: dict[str, Any], profile_root: Path, namespace: str) -> None:
    """Point the Directory already present in an assembled graph at one project."""
    directories = [
        container for container in (manifest.get("containers") or {}).values()
        if worker_name(container.get("worker", "")) == "iii-directory"
    ]
    if not directories:
        raise ValueError("the assembled stack brings no iii-directory; a kit needs one")
    config = directory_profile_config(profile_root)
    for container in directories:
        container["config_name"] = scoped_config_name(namespace, "directory")
        container.setdefault("config_override", {}).update(config)


def clear_directory_profile_root(manifest: dict[str, Any]) -> None:
    """Remove preparation-only paths before the assembled project is frozen."""
    keys = directory_profile_config(Path("/unused")).keys()
    for container in (manifest.get("containers") or {}).values():
        if worker_name(container.get("worker", "")) != "iii-directory":
            continue
        config = container.get("config_override") or {}
        for key in keys:
            config.pop(key, None)
        if not config:
            container.pop("config_override", None)


def project_scaffold(
    contract: dict[str, Any],
    namespace: str,
    data_dir: Path,
    env_file: str | None,
    environment: dict[str, str],
    template: dict[str, Any] | None = None,
    template_packages: dict[str, str] | None = None,
    profile_root: Path | None = None,
    group_id: str | None = None,
    assembling: bool = False,
    subject_confinement: list[str] | None = None,
    subject_home: str | None = None,
) -> dict[str, Any]:
    """The Compose project one group starts, or with no group the stack the
    execution assembles once for all of them.

    `subject_confinement` is the command that starts the subject's shell
    confined (scripts/confine_subject.py and what it closes and opens), and
    `subject_home` the folder a session then works in when its test names none.

    Assembling, the model's provider and the Directory are not declared: a
    worker a declared one depends on (Harness brings both) arrives from its
    graph with the graph's pin, and a second declaration of it conflicts with
    that pin. The launcher asks for whichever no graph brought.

    Without a template it is the stack the contract carries — assembled once,
    its lock beside it — with only what is per group stamped on: namespace,
    runner data and configuration, credentials. Its workers keep the versions
    the lock was taken for. With a template, the template is the project and
    every package it declares takes the version the execution's lock
    resolved, or `latest`."""
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,62}[a-z0-9]", namespace):
        raise ValueError("project namespace must be lowercase kebab-case")
    if not data_dir.is_absolute():
        raise ValueError("data directory must be absolute")

    scenarios = {
        scenario for group in contract["suite"]["groups"] for scenario in group.get("scenarios", [])
    }
    harness_override = {}
    # spawn_depth_cap reads the cap it proves; 1 is the cheapest that still
    # refuses a spawn.
    if "spawn_depth_cap" in scenarios:
        harness_override["max_depth"] = 1

    declared_environment: dict[str, dict[str, str]] = {}
    for key, value in environment.items():
        worker, separator, name = key.partition(".")
        if not separator or not re.fullmatch(r"[A-Z][A-Z0-9_]*", name):
            raise ValueError(f"invalid container environment assignment: {key}")
        declared_environment.setdefault(worker, {})[name] = value

    runtime = contract.get("runtime") or {}
    locked = {
        worker_name(entry["worker"]): entry["resolved"]["version"]
        for entry in ((runtime.get("lock") or {}).get("containers") or {}).values()
    }

    # The project is the template when there is one and the stack otherwise.
    # Add the runner and the campaign's provider to either project. Templates
    # only enable their own default providers; credentials alone cannot start
    # the provider selected by the campaign.
    if env_file and not Path(env_file).is_absolute():
        raise ValueError("env file must be absolute")
    manifest = copy.deepcopy(template if template is not None else (runtime.get("compose") or declared_base()))
    containers = manifest.setdefault("containers", {})
    # A worker the stack built from a commit is a path:// worker that is
    # still the package it was built from, known by its path.
    commits = runtime.get("commits") or {}
    assembled = (runtime.get("compose") or {}).get("containers") or {}
    package_of = package_identity(contract)

    def current(package: str | None) -> str | None:
        """A package by its own name: a template may use an old one (`console` for `ade`)."""
        return (template_packages or {}).get(package, package)

    def declares(package: str) -> bool:
        return any(current(package_of(item)) == current(package) for item in containers.values())

    if template is not None:
        # A stack with a template is the template plus what the stack adds: a
        # stack container pins a worker the template declares (below) and
        # joins the project when the template has none, as the onboarding
        # tour's worker does on the `harness` template. Only what the stack
        # declares, the lock's roots: the rest of the assembled graph arrives
        # through the template's own workers.
        # The runner keeps its own way in, `compose::add` with its
        # dependencies, which the template does not declare.
        roots = set((runtime.get("lock") or {}).get("graphs") or {}) or {
            package_of(container) for container in assembled.values()
        }
        added = []
        for name, container in assembled.items():
            package = package_of(container)
            if package not in roots or package == RUNNER or package in runtime.get("test_workers", ()):
                continue
            if declares(package):
                # The template's worker runs under what the stack states for
                # it, key by key over the template's own settings. A worker
                # built from a commit carries its build's defaults instead,
                # which go under the template's below.
                if str(container.get("worker", "")).startswith("package://"):
                    for item in containers.values():
                        if current(package_of(item)) == current(package):
                            for key in ("config_override", "environment"):
                                if container.get(key):
                                    item[key] = merged(item.get(key) or {}, container[key])
                continue
            if name in containers:
                raise ValueError(f"container {name} is already used by another worker")
            containers[name] = copy.deepcopy(container)
            added.append(name)
        # The assembled order names graph workers the template may not declare;
        # Compose refuses a `start_after` on one it does not.
        for name in added:
            if "start_after" in containers[name]:
                containers[name]["start_after"] = [
                    dependency for dependency in containers[name]["start_after"] if dependency in containers
                ]

    if not declares(RUNNER):
        containers.setdefault(RUNNER, {"worker": f"package://{RUNNER}", "version": DEFAULT_SELECTOR})
    group_scenarios = scenarios | set(runtime.get("scenarios", ()))
    if group_id is not None:
        group = next((group for group in contract["suite"]["groups"] if group["id"] == group_id), None)
        if group is None:
            raise ValueError(f"unknown campaign group: {group_id}")
        group_scenarios = set(group["scenarios"])
    # A worker only some tests need joins only where one of them runs. The
    # stack assembled for the whole suite carries it when any group needs it; a
    # group that does not leaves it out again, with what only it brought in.
    needed = {package for package, tests in TEST_WORKERS.items() if tests & group_scenarios}
    test_added = set()
    for package in sorted(needed):
        if not declares(package):
            if package in containers:
                raise ValueError(f"container {package} is already used by another worker")
            version = TEST_WORKER_VERSIONS.get(package, DEFAULT_SELECTOR)
            containers[package] = {"worker": f"package://{package}", "version": version}
            test_added.add(package)
    if template is None and runtime.get("lock"):
        graphs = runtime["lock"].get("graphs") or {}
        # Only what preparation added: one the stack declares stays.
        unneeded = set(runtime.get("test_workers", TEST_WORKERS)) - needed
        others = {node for root, nodes in graphs.items() if root not in unneeded for node in nodes}
        for name in {node for package in unneeded for node in (package, *graphs.get(package, []))} - others:
            containers.pop(name, None)
    provider = contract["suite"]["subject"]["provider"]
    if not re.fullmatch(r"[a-z][a-z0-9-]*", provider):
        raise ValueError("suite.subject.provider must be a provider package name")
    provider_package = f"provider-{provider}"
    if not assembling and not declares(provider_package):
        if provider_package in containers:
            raise ValueError(f"container {provider_package} is already used by another worker")
        containers[provider_package] = {"worker": f"package://{provider_package}", "version": DEFAULT_SELECTOR}
    package_names: dict[str, list[str]] = {}
    for name, container in containers.items():
        source = container.get("worker", "")
        # Only the executor's private env files may supply credentials.
        container.pop("env_file", None)
        if source.startswith("path://"):
            path = Path(source.removeprefix("path://"))
            if not path.is_absolute() and (not source.startswith("path://./") or ".." in path.parts):
                raise ValueError(f"declared worker {name} must stay inside its project")
            continue
        if not source.startswith("package://"):
            raise ValueError(f"declared worker {name} has an unsupported source: {source}")
        package = worker_name(source)
        renamed = (template_packages or {}).get(package, package)
        if renamed != package:
            container["worker"] = source[: -len(package)] + renamed
            package = renamed
        if template is not None:
            # A template's own pin is its author's, not ours: a fixture checked
            # out at an old commit would otherwise downgrade the very
            # application under test. It runs what the execution locked. A
            # test worker added above keeps its version until there is a lock.
            unlocked = container["version"] if name in test_added else DEFAULT_SELECTOR
            container["version"] = locked.get(package, unlocked)
        package_names.setdefault(package, []).append(name)
    if template is not None:
        # A worker the stack built from a commit runs that build, not the
        # template's package: its source, start and folder change, and the
        # build's default config and env go under the template's own, as
        # they do for any worker built from a commit. The dependencies are
        # declared beside it.
        for pinned, pin in commits.items():
            for name in package_names.pop(pin["worker"], []):
                container = containers[name]
                container.pop("version", None)
                container["worker"] = assembled[pinned]["worker"]
                container["scripts"] = {**(container.get("scripts") or {}), "run": assembled[pinned]["scripts"]["run"]}
                container["working_dir"] = assembled[pinned].get("working_dir", ".")
                if pin.get("config"):
                    container["config_override"] = merged(pin["config"], container.get("config_override") or {})
                if pin.get("env"):
                    container["environment"] = {**pin["env"], **(container.get("environment") or {})}
            for dependency in pin.get("dependencies") or []:
                if dependency in package_names:
                    continue
                if dependency in containers:
                    raise ValueError(f"container {dependency} is not the {dependency} worker {pin['worker']} depends on")
                containers[dependency] = copy.deepcopy(assembled[dependency])
                package_names[dependency] = [dependency]
        # Compose expands dependencies by container name, so a template that
        # renamed a role has to point at the name its own project uses.
        for container in containers.values():
            if "start_after" in container:
                container["start_after"] = [
                    dependency if dependency in containers else package_names.get(
                        (template_packages or {}).get(dependency, dependency), [dependency]
                    )[0]
                    for dependency in container["start_after"]
                ]
    for name, container in containers.items():
        worker = package_of(container)
        if worker in declared_environment:
            container.setdefault("environment", {}).update(sorted(declared_environment[worker].items()))
        if worker == RUNNER:
            container["config_name"] = scoped_config_name(namespace, "harness-e2e")
            container["config_override"] = {
                "data_dir": str(data_dir),
                "control_database": "primary",
                "control_namespace": namespace,
            }
            # The system under test the results name: the stack the lock
            # resolved and its digest. Without these the runner names the
            # checkout it was built from, which is not what ran.
            # Only once the stack is locked: `prepare assemble` scaffolds
            # before the lock exists, while a worker built from a commit
            # already reports `@<sha7>`, and nothing has run yet to name.
            versions = {package: version for package, version in built_versions(locked, contract).items()
                        if isinstance(version, str) and version.strip() not in ("", "unknown")}
            if versions and runtime.get("lock"):
                container.setdefault("environment", {}).update({
                    "HARNESS_E2E_STACK_MODE": "registry",
                    "HARNESS_E2E_STACK_VERSIONS": canonical(versions),
                    "HARNESS_E2E_STACK_DIGEST": canonical_sha256(runtime["lock"]),
                })
        elif worker == APPLICATION and harness_override:
            container["config_name"] = scoped_config_name(namespace, "harness")
            container.setdefault("config_override", {}).update(harness_override)
        elif worker == "database":
            # The runner's `primary` database, the package's built-in default,
            # declared: iii 0.24.3+ injects the package's published default
            # (`{}`) as the live value, which hides the one the worker seeds.
            databases = container.setdefault("config_override", {}).setdefault("databases", {})
            databases.setdefault("primary", {"url": DATABASE_PRIMARY_URL})
        # Compose 0.24.2 derives `<namespace>-<container>` for the rest and
        # refuses to start when that exceeds 64 characters, which a long group
        # id reaches: only then name the container ourselves.
        if "config_name" not in container and len(f"{namespace}-{name}") > 64:
            container["config_name"] = scoped_config_name(namespace, name)
    if profile_root is not None and not assembling:
        config = directory_profile_config(profile_root)
        if "iii-directory" not in package_names and template is None and runtime.get("lock"):
            # A frozen start cannot add a worker its lock does not name.
            raise ValueError("the assembled stack brings no iii-directory; an agent profile needs one")
        if "iii-directory" not in package_names:
            containers["iii-directory"] = {
                "worker": "package://iii-directory",
                "version": locked.get("iii-directory", DEFAULT_SELECTOR),
            }
            package_names["iii-directory"] = ["iii-directory"]
        for name in package_names["iii-directory"]:
            containers[name]["config_name"] = scoped_config_name(namespace, "directory")
            containers[name].setdefault("config_override", {}).update(config)
    # The assembled stack is frozen into the contract: no per-attempt path in it.
    if env_file and not assembling:
        scope_credentials(containers, env_file, package_of)
    if subject_confinement:
        # Compose starts a package through its `scripts.run` when it has one,
        # with III_PACKAGE_DIR naming the package's folder: the one place
        # among Compose's packages the worker still has to read and execute.
        # One the stack builds itself has a start of its own, which is refused.
        shells = [name for name, container in containers.items() if package_of(container) == SUBJECT_SHELL]
        if not shells:
            raise ValueError(f"subject confinement needs the stack's {SUBJECT_SHELL} package, the subject's shell")
        for name in shells:
            scripts = containers[name].get("scripts") or {}
            if scripts.get("run"):
                raise ValueError(f"container {name} has a start script of its own; subject confinement would replace it")
            containers[name]["scripts"] = {**scripts, "run": (
                f'exec {shlex.join(subject_confinement)} --allow "$III_PACKAGE_DIR" -- "$III_PACKAGE_DIR/{SUBJECT_SHELL}"'
            )}
        # A session whose test names no folder works in the project directory,
        # which the confined shell cannot read.
        for container in containers.values():
            if package_of(container) == APPLICATION:
                container.setdefault("config_override", {}).setdefault("default_filesystem_root", subject_home)
    # iii telemetry stays off in every worker, whatever the Compose daemon
    # that starts it inherited (a developer's own daemon, say).
    for container in containers.values():
        container.setdefault("environment", {})["III_TELEMETRY_ENABLED"] = "false"
    manifest.update({
        "namespace": namespace,
        "startup_timeout": "5m",
        "stop_timeout": "30s",
        "containers": containers,
    })
    return manifest


def stage_relative_workers(manifest: dict[str, Any], source_root: Path, project_root: Path) -> None:
    """Keep non-template path://./ workers' source/build layout after relocation.

    Only explicitly declared local source directories are staged, never an
    entire Compose runtime. Absolute commit build URIs/scripts are unchanged;
    templates already scaffold their local sources inside the private project.
    """
    import shutil

    source_base = source_root.resolve(strict=True)
    project_base = project_root.resolve(strict=True)
    for name, container in manifest["containers"].items():
        uri = str(container.get("worker", ""))
        if not uri.startswith("path://./"):
            continue
        relative = Path(uri.removeprefix("path://"))
        if relative == Path(".") or ".." in relative.parts:
            raise ValueError(f"local worker {name} must name a source directory inside its project")
        source = source_root / relative
        destination = project_root / relative
        if not source.resolve(strict=True).is_relative_to(source_base):
            raise ValueError(f"local worker {name} source escapes its project")
        if not destination.resolve().is_relative_to(project_base):
            raise ValueError(f"local worker {name} destination escapes private runtime")
        for path in (source, *source.parents, *source.rglob("*")):
            if path.is_symlink():
                raise ValueError(f"local worker {name} source contains a symlink")
        if not source.is_dir():
            raise ValueError(f"local worker {name} source must be a directory")
        working = container.get("working_dir")
        if working and not Path(working).is_absolute() and Path(working) != Path("."):
            # A separate relative cwd needs its own source ownership, not an
            # implicit copy of unrelated runtime folders from the old project.
            if not (source_root / working).resolve().is_relative_to(source.resolve()):
                raise ValueError(f"local worker {name} working_dir must stay inside its source directory")
        shutil.copytree(source, destination, dirs_exist_ok=True)


def jwt_claims(token: str) -> dict[str, Any]:
    """The claims of a JWT, unverified; empty for anything else."""
    try:
        payload = token.split(".")[1]
        claims = json.loads(base64.urlsafe_b64decode(payload + "=" * (-len(payload) % 4)))
    except (IndexError, ValueError):
        return {}
    return claims if isinstance(claims, dict) else {}


def subscription_login(
    contract: dict[str, Any], environ: dict[str, str], root: Path, now: float
) -> tuple[str, dict[str, Any]] | None:
    """The login a subscription provider starts with, written below `root`
    (mode 700, the file 600) from the access token the group received and
    nothing else: the provider's environment assignment pointing at it, and
    evidence of it without the token. None when the subject's provider takes
    an API key, or when its token was not given or the stack withholds it,
    which is said out loud: the provider starts signed out. A token that is already dead is an error."""
    provider = contract["suite"]["subject"]["provider"]
    if provider not in SUBSCRIPTION_LOGINS:
        return None
    variable, home, name = SUBSCRIPTION_LOGINS[provider]
    if variable in withheld_credentials(contract):
        print(f"[WARN] {variable} is withheld by the stack; provider-{provider} starts without a credential",
              file=sys.stderr)
        return None
    token = environ.get(variable, "")
    if not token:
        print(f"[WARN] {variable} is not set; provider-{provider} starts without a credential", file=sys.stderr)
        return None
    expires_at: float | None
    if provider == "openai-codex":
        claims = jwt_claims(token)
        expires_at = claims["exp"] if isinstance(claims.get("exp"), (int, float)) else None
        account = environ.get("CODEX_ACCOUNT_ID") or (claims.get(CODEX_AUTH_CLAIM) or {}).get("chatgpt_account_id")
        login: dict[str, Any] = {
            "auth_mode": "chatgpt",
            "tokens": {"access_token": token, **({"account_id": account} if account else {})},
        }
    else:
        milliseconds = environ.get("CLAUDE_CODE_EXPIRES_AT", "")
        if milliseconds and not milliseconds.isdigit():
            raise ValueError("CLAUDE_CODE_EXPIRES_AT must be epoch milliseconds")
        expires_at = int(milliseconds) / 1000 if milliseconds else None
        login = {"claudeAiOauth": {"accessToken": token, **({"expiresAt": int(milliseconds)} if milliseconds else {})}}
    if expires_at is not None and expires_at <= now + 60:
        raise ValueError(f"{variable} expired before the group started; provider-{provider} would start signed out")
    # A pasted token (GitHub) is not refreshed: said when it may not last the
    # group (its run timeout and fifteen minutes to start its stack).
    budget = int(environ.get("HARNESS_E2E_RUN_TIMEOUT_SECONDS") or 10800) + 900
    if expires_at is not None and expires_at < now + budget:
        at = datetime.fromtimestamp(expires_at, timezone.utc).isoformat()
        print(f"[WARN] {variable} expires at {at}, before the group's deadline; "
              f"provider-{provider} may be signed out before the group ends", file=sys.stderr)
    folder = root / provider
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    folder.chmod(0o700)
    descriptor = os.open(folder / name, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    os.fchmod(descriptor, 0o600)
    with os.fdopen(descriptor, "w") as file:
        json.dump(login, file)
    evidence = {
        "provider": provider,
        "source": "env",
        "expires_at": None if expires_at is None else datetime.fromtimestamp(expires_at, timezone.utc).isoformat(),
    }
    return f"provider-{provider}.{home}={folder}", evidence


def started_by_iii(row: dict[str, Any], by_pid: dict[Any, dict[str, Any]]) -> bool:
    """Whether an `iii` process is among the row's ancestors in one inventory.
    Compose names itself `iii:c:<namespace>` and the engine it manages
    `iii:e:<namespace>`, truncated as `comm` is."""
    seen = set()
    parent = by_pid.get(row.get("ppid"))
    while parent is not None and parent.get("pid") not in seen:
        name = Path(str(parent.get("comm", ""))).name
        if name == "iii" or name.startswith("iii:"):
            return True
        seen.add(parent.get("pid"))
        parent = by_pid.get(parent.get("ppid"))
    return False


def compose_evidence(
    contract: dict[str, Any],
    compose_path: Path,
    namespace: str,
    lifecycle: dict[str, Any],
    workers_payload: dict[str, Any],
    processes: dict[str, Any],
) -> dict[str, Any]:
    worker_rows = workers_payload.get("workers")
    if not isinstance(worker_rows, list):
        raise ValueError("engine worker evidence must contain a workers array")

    # What the project was asked to run is the compose it was assembled from.
    requested = declared_workers(compose_path)
    observed = observed_versions(workers_payload, namespace)
    # The engine lists a worker by its container name, which a template picks
    # freely (Linkly runs `ade` as `console`). Compose already gated the start;
    # a container the engine does not report is drift to show, never a reason
    # to discard a finished run.
    containers = (load_yaml(compose_path.read_text()) or {}).get("containers") or {}
    missing = sorted(
        name for name, container in containers.items()
        if str(container.get("worker", "")).startswith("package://") and name not in observed
    )
    # The declaration carries a selector, so the versions that matter are the
    # ones the engine ended up installing. They are recorded, not compared.
    version_report_warnings: list[str] = []
    if missing:
        version_report_warnings.append(
            "containers the engine did not report: " + ", ".join(missing)
        )

    forbidden = "iii" + "-worker"
    for phase, rows in processes.items():
        if not isinstance(rows, list):
            raise ValueError(f"process inventory {phase} must be an array")
        if not all(isinstance(row, dict) for row in rows):
            raise ValueError(f"process inventory {phase} contains an invalid row")
        by_pid = {row.get("pid"): row for row in rows}
        for row in rows:
            command = str(row.get("comm", ""))
            executable = str(row.get("args", "")).split(maxsplit=1)[0]
            if Path(command).name == forbidden or Path(executable).name == forbidden:
                # Compose boots a VM worker through it; one that iii did not
                # start is lifecycle outside Compose.
                if not started_by_iii(row, by_pid):
                    raise ValueError(f"forbidden lifecycle executable observed during {phase}")

    return {
        "contract_sha256": canonical_sha256(contract),
        "compose_sha256": f"sha256:{hashlib.sha256(compose_path.read_bytes()).hexdigest()}",
        "namespace": namespace,
        "runtime": {
            "cli": contract["runtime"]["cli"],
            "requested_roots": dict(sorted(requested.items())),
            "observed_versions": dict(sorted(observed.items())),
            "version_report_warnings": version_report_warnings,
        },
        "lifecycle": lifecycle,
        "processes": processes,
        "forbidden_lifecycle_executable_absent": True,
    }


def validate_runtime_layout(
    artifact_root: Path, runtime_root: Path, allowed_root: Path, compose_path: Path | None = None,
) -> None:
    """Runtime state and provider secrets must never enter the uploaded tree."""
    artifact = artifact_root.resolve(strict=True)
    runtime = runtime_root.resolve(strict=True)
    allowed = allowed_root.resolve(strict=True)
    if artifact == allowed or not artifact.is_relative_to(allowed):
        raise ValueError("artifact root must remain below the canonical target directory")
    if artifact.is_relative_to(runtime) or runtime.is_relative_to(artifact):
        raise ValueError("runtime and artifact roots must not overlap")
    if compose_path is not None:
        # The manifest may not exist yet; resolve its existing parents too.
        for path in (compose_path, compose_path.with_suffix(".lock")):
            if path.is_symlink() or not path.resolve().is_relative_to(runtime):
                raise ValueError("Compose manifest and lock must remain inside the private runtime root")


def export_compose_files(
    compose_path: Path, runtime_root: Path, artifact_root: Path, allowed_root: Path, final: bool = False,
) -> None:
    """Export only owned manifest/lock bytes, never env, login, data or state.

    The pre-up manifest is the evidence input; cleanup retains it and writes a
    separate final manifest. Locks always reflect Compose's last factual file.
    Packaging still rejects credentials in either export, without rewriting it.
    """
    import shutil
    import stat

    validate_runtime_layout(artifact_root, runtime_root, allowed_root, compose_path)
    stack = artifact_root / "stack"
    sources = [(compose_path, "worker-compose.yaml"), (compose_path.with_suffix(".lock"), "worker-compose.lock")]
    exports = []
    for source, name in sources:
        # Reject symlink components even when they point within the runtime.
        for part in (source, *source.parents):
            if part.is_symlink():
                raise ValueError("Compose export source must not contain symlinks")
        if not source.exists():
            continue  # Early failures may have no project or lock yet.
        if not stat.S_ISREG(source.stat().st_mode):
            raise ValueError("Compose export source must be a regular file")
        destination = stack / name
        if final and name.endswith(".yaml") and destination.exists():
            destination = stack / "worker-compose-final.yaml"
        exports.append((source, destination))
    for _, destination in exports:
        for part in (destination, *destination.parents):
            if part.is_symlink():
                raise ValueError("Compose export destination must not contain symlinks")
        if not destination.resolve().is_relative_to(artifact_root.resolve(strict=True)):
            raise ValueError("Compose export destination escapes artifacts")
    stack.mkdir(exist_ok=True)
    for source, destination in exports:
        shutil.copyfile(source, destination)


def kit_assets(project_root: Path, output_root: Path) -> dict[str, Any]:
    """Copy the files a native kit install produced and bind every byte."""
    import shutil

    project = project_root.resolve(strict=True)
    if output_root.exists():
        raise ValueError("kit asset output already exists")
    lock = project / "kits.lock"
    if lock.is_symlink() or not lock.is_file():
        raise ValueError("an applied kit must produce a regular kits.lock")
    # What the lock lists is what the kit's readers get. A file of it that is
    # not here, or holds other bytes, would be left out of every group unseen:
    # a Directory that installed the kit under another skills folder leaves
    # exactly that. A path two kits list is right when it is either's.
    listed: dict[Path, dict[Any, str]] = {}
    for kit, installed in ((load_yaml(lock.read_text()) or {}).get("kits") or {}).items():
        for path, owner in ((installed or {}).get("files") or {}).items():
            relative = Path(path)
            if relative.parts[:1] == ("skills",):
                relative = Path(".iii/registry-skills", *relative.parts[1:])
            elif relative.parts[:1] != ("agents",):
                continue  # a coding agent's copy, kept outside the project
            if isinstance(owner, dict) and owner.get("skipped") is not True:
                listed.setdefault(relative, {})[owner.get("sha256")] = kit
    for relative, digests in sorted(listed.items()):
        item = project / relative
        held = ".." not in relative.parts and not item.is_symlink() and item.is_file()
        if not held or hashlib.sha256(item.read_bytes()).hexdigest() not in digests:
            raise ValueError(f"kits.lock lists {relative} for {', '.join(sorted(digests.values()))}, and the "
                             f"project {'holds other bytes there' if held else 'does not hold it'}")
    output_root.mkdir(parents=True)
    shutil.copyfile(lock, output_root / "kits.lock")
    files = []
    for relative_root in (Path("agents"), Path(".iii/registry-skills")):
        source_root = project / relative_root
        if not source_root.exists():
            continue
        if source_root.is_symlink() or not source_root.is_dir():
            raise ValueError(f"kit asset root must be a directory: {relative_root}")
        for source in sorted(source_root.rglob("*")):
            if source.is_symlink():
                raise ValueError(f"kit assets must not contain symlinks: {source.relative_to(project)}")
            if source.is_dir():
                continue
            if not source.is_file() or (source.suffix != ".md" and source.name != ".iii-skill-complete"):
                raise ValueError(f"kit assets must be Markdown files or native skill markers: {source.relative_to(project)}")
            relative = source.relative_to(project)
            destination = output_root / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, destination)
            files.append({
                "path": relative.as_posix(),
                "sha256": f"sha256:{hashlib.sha256(source.read_bytes()).hexdigest()}",
            })
    manifest = {
        "lock_sha256": f"sha256:{hashlib.sha256(lock.read_bytes()).hexdigest()}",
        "files": files,
    }
    (output_root / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    return manifest


def kit_skills(directory: Path) -> list[Path]:
    """The skill files of a kit's folder, refusing what iii-directory would not install."""
    root = directory / "skills"
    if not os.path.lexists(root):
        return []
    if root.is_symlink() or not root.is_dir():
        raise ValueError("skills must be a directory, not a symlink")
    files = []
    for path in sorted(root.rglob("*")):
        if path.is_symlink():
            raise ValueError(f"kit skills must not be symlinks: {path.relative_to(directory)}")
        if path.is_dir():
            continue
        if not path.is_file() or path.suffix != ".md":
            raise ValueError(f"kit skills must be regular Markdown files: {path.relative_to(directory)}")
        files.append(path)
    return files


def install_path_kit(project_root: Path, directory: Path, requested: str | None = None,
                     compose_lock: Path | None = None) -> None:
    """Install a kit from a local directory the way the Directory would have:
    its agents under agents/ and its skills under
    .iii/registry-skills/<name>/, and an entry in kits.lock listing each file. A
    `commit:` kit names its `requested` entry; its directory is the copy
    preparation fetched, which says nothing about what ran, so it is left out.
    Such a kit adds no workers, so with `compose_lock` every worker its
    manifest lists must already run in the stack: a package the lock
    resolved, or a container of the compose file beside it, where a worker
    built from a commit is declared as path:// and never locked."""
    import yaml

    manifest = load_yaml((directory / "iii.kit.yaml").read_text())
    name, version = manifest.get("name"), str(manifest.get("version"))
    agents = sorted((directory / "agents").glob("*.md"))
    if not name or not manifest.get("version") or not agents:
        raise ValueError(f"{directory} needs iii.kit.yaml name and version, and agents/*.md")
    skills = kit_skills(directory)
    segments = str(name).split("/")
    if skills and (len(segments) != 2 or any(part in ("", ".", "..") or "\\" in part for part in segments)):
        raise ValueError(f"kit {name} has skills, so its name must be <handle>/<kit>")
    # ponytail: names only, not the manifest's version ranges, and against the
    # lock as the kits before this one left it; check ranges if a source kit
    # ever needs a newer worker than the stack resolves.
    if compose_lock is not None:
        compose = compose_lock.with_suffix(".yaml")
        containers = {
            **((load_yaml(compose.read_text()) or {}).get("containers") or {} if compose.is_file() else {}),
            **((load_yaml(compose_lock.read_text()) or {}).get("containers") or {}),
        }
        running = {*containers, *(worker_name(str(c.get("worker", ""))) for c in containers.values()
                                  if isinstance(c, dict))}
        missing = sorted(set(manifest.get("workers") or {}) - running)
        if missing:
            raise ValueError(f"kit {name} needs {', '.join(missing)}, which the stack does not run; "
                             f"{requested or 'a path kit'} adds no workers, so declare them in the stack")
    project = project_root.resolve(strict=True)
    lock_path = project / "kits.lock"
    lock = load_yaml(lock_path.read_text()) if lock_path.is_file() else {"version": 1, "kits": {}}
    (project / "agents").mkdir(exist_ok=True)
    files = {}
    for source in agents:
        if source.is_symlink() or not source.is_file():
            raise ValueError(f"kit agent must be a regular file: {source}")
        content = source.read_bytes()  # read once: the digest is of the bytes installed
        (project / "agents" / source.name).write_bytes(content)
        files[f"agents/{source.name}"] = {"sha256": hashlib.sha256(content).hexdigest()}
    for source in skills:
        relative = Path(name) / source.relative_to(directory / "skills")
        destination = project / ".iii/registry-skills" / relative
        if any(part.is_symlink() for part in (destination, *destination.parents) if part.is_relative_to(project)):
            raise ValueError(f"kit skill destination must not contain symlinks: {destination}")
        destination.parent.mkdir(parents=True, exist_ok=True)
        # ponytail: overwrites what is there, as a Registry kit of the same name must be replaced; a kit
        # whose handle is a worker's name would replace that worker's skills, refuse it if one ever exists.
        content = source.read_bytes()
        destination.write_bytes(content)
        files[f"skills/{relative.as_posix()}"] = {"sha256": hashlib.sha256(content).hexdigest()}
    # The kit this one replaces may list skills this one dropped: left on disk, kit_assets would freeze them.
    for key in ((lock.get("kits") or {}).get(name) or {}).get("files") or {}:
        stale = project / ".iii/registry-skills" / key.removeprefix("skills/")
        if key.startswith(f"skills/{name}/") and key not in files and ".." not in stale.parts and not any(
                part.is_symlink() for part in stale.parents if part.is_relative_to(project)):
            stale.unlink(missing_ok=True)
    # As when the Directory installs a kit by name: it is no longer one to keep out.
    removed = [kit for kit in lock.pop("removed", None) or [] if kit != name]
    if removed:
        lock["removed"] = removed
    lock.setdefault("kits", {})[name] = {
        "requested": requested or f"path:{directory}",
        "version": version,
        **({"source": "commit"} if requested else {"source": "path", "directory": str(directory)}),
        "installed_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workers": manifest.get("workers") or {},
        "files": files,
    }
    lock_path.write_text(yaml.safe_dump(lock, sort_keys=False))


def kit_agent_ids(lock_path: Path, selected: str | None = None) -> list[str]:
    """Profiles the installed kits own, plus the profile selected by the suite."""
    lock = load_yaml(lock_path.read_text())
    kits = require_keys(lock, {"version", "kits"}, "kits.lock").get("kits")
    if not isinstance(kits, dict):
        raise ValueError("kits.lock.kits must be an object")
    ids = {selected} if selected else set()
    for kit, installed in kits.items():
        installed = require_keys(installed, {"files"}, f"kits.lock.kits.{kit}")
        files = installed.get("files")
        if not isinstance(files, dict):
            raise ValueError(f"kits.lock.kits.{kit}.files must be an object")
        for path, owner in files.items():
            match = re.fullmatch(r"agents/([A-Za-z0-9][A-Za-z0-9._-]*)\.md", path)
            if match and isinstance(owner, dict) and owner.get("skipped") is not True:
                ids.add(match.group(1))
    if not all(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*", value) for value in ids):
        raise ValueError("agent profile ids must be safe file names")
    return sorted(ids)


def assert_lock_preserves_workers(before_path: Path, after_path: Path) -> None:
    """A kit may add workers, but cannot replace one the stack already resolved."""
    before = require_keys(load_yaml(before_path.read_text()), {"containers"}, "worker lock before kit")
    after = require_keys(load_yaml(after_path.read_text()), {"containers"}, "worker lock after kit")
    before_containers = before.get("containers")
    after_containers = after.get("containers")
    if not isinstance(before_containers, dict) or not isinstance(after_containers, dict):
        raise ValueError("worker locks must contain container objects")
    changed = []
    for name, entry in before_containers.items():
        current = after_containers.get(name)
        old_resolved = entry.get("resolved") if isinstance(entry, dict) else None
        new_resolved = current.get("resolved") if isinstance(current, dict) else None
        old = (entry.get("worker"), old_resolved.get("version") if isinstance(old_resolved, dict) else None)
        new = (current.get("worker"), new_resolved.get("version") if isinstance(new_resolved, dict) else None) \
            if isinstance(current, dict) else None
        if new != old:
            changed.append(name)
    if changed:
        raise ValueError("kit changed existing worker source or version: " + ", ".join(sorted(changed)))


def restore_kit_assets(contract: dict[str, Any], source_root: Path, project_root: Path) -> None:
    """Restore exactly the kit lock, profiles and skills frozen at preparation."""
    identity = (contract.get("runtime") or {}).get("kits") or {}
    expected = identity.get("assets")
    if expected is None:
        return
    source = source_root.resolve(strict=True)
    project = project_root.resolve(strict=True)
    entries = [(Path("kits.lock"), identity.get("lock_sha256"))]
    entries.extend((Path(item["path"]), item["sha256"]) for item in expected)
    copies = []
    for relative, digest in entries:
        if relative.is_absolute() or ".." in relative.parts or relative == Path("."):
            raise ValueError("kit asset path must stay inside its snapshot")
        allowed = relative == Path("kits.lock") or (
            relative.parts[:1] == ("agents",) and relative.suffix == ".md"
        ) or (
            relative.parts[:2] == (".iii", "registry-skills")
            and (relative.suffix == ".md" or (
                len(relative.parts) >= 4 and relative.name == ".iii-skill-complete"
            ))
        )
        if not allowed:
            raise ValueError(f"unsupported kit asset path: {relative}")
        item = source / relative
        if item.is_symlink() or not item.is_file() or not item.resolve().is_relative_to(source):
            raise ValueError(f"kit asset is not a regular snapshot file: {relative}")
        observed = f"sha256:{hashlib.sha256(item.read_bytes()).hexdigest()}"
        if observed != digest:
            raise ValueError(f"kit asset digest mismatch: {relative}")
        destination = project / relative
        parents = []
        parent = destination.parent
        while parent != project:
            if not parent.is_relative_to(project):
                raise ValueError(f"kit asset destination escapes its project: {relative}")
            parents.append(parent)
            parent = parent.parent
        if destination.is_symlink() or (destination.exists() and not destination.is_file()):
            raise ValueError(f"kit asset destination must be a regular file: {relative}")
        for parent in parents:
            if parent.is_symlink() or (parent.exists() and not parent.is_dir()):
                raise ValueError(f"kit asset destination contains an unsafe parent: {relative}")
        copies.append((item, destination, relative, parents))
    for item, destination, relative, parents in copies:
        destination.parent.mkdir(parents=True, exist_ok=True)
        if any(parent.is_symlink() or not parent.resolve().is_relative_to(project) for parent in parents):
            raise ValueError(f"kit asset destination escapes its project: {relative}")
        staged = None
        try:
            with tempfile.NamedTemporaryFile(dir=destination.parent, delete=False) as temporary:
                staged = Path(temporary.name)
                temporary.write(item.read_bytes())
            os.replace(staged, destination)
        finally:
            if staged is not None:
                staged.unlink(missing_ok=True)


def iii_error(stderr: str) -> dict[str, str]:
    """The code and message of the last error `iii trigger` printed; an error
    in plain text is its message. Nothing when it printed none."""
    starts = [match.end() for match in III_ERROR.finditer(stderr)]
    if not starts:
        return {}
    text = stderr[starts[-1]:].strip()
    try:
        answered, _ = json.JSONDecoder().raw_decode(text)
    except ValueError:
        answered = None
    if not isinstance(answered, dict):
        answered = {"message": text.splitlines()[0] if text else ""}
    error = {}
    if isinstance(answered.get("code"), str) and answered["code"]:
        error["code"] = answered["code"]
    message = answered.get("message")
    if isinstance(message, str) and message.strip():
        message = " ".join(message.split())
        if len(message) > FAILURE_MESSAGE_LIMIT:
            message = message[:FAILURE_MESSAGE_LIMIT - 1] + "…"
        error["message"] = message
    return error


def failure_record(
    phase: str,
    exit_code: int,
    attempt: int = 1,
    reason: str | None = None,
    line: int | None = None,
    function: str | None = None,
    stderr: str = "",
    earlier: list[dict[str, Any]] | None = None,
    credentials: dict[str, str] | None = None,
) -> dict[str, Any]:
    """A group's `failure.json`: the phase it failed in and why. When the
    call that failed was iii's, its code and message (`function` names the
    call) are the cause, and the error says so unless the launcher gave a
    reason of its own. Earlier attempts of the group come along.

    The credentials the group received are redacted out of it here, before
    the message is cut short (a cut could leave part of one), so packaging
    never has to withhold the record of why the group failed."""
    credentials = credentials or {}
    stderr = redact_text(stderr, credentials)
    reason = redact_text(reason, credentials) if reason else reason
    answered = iii_error(stderr) if function else {}
    if not reason and function:
        cause = ": ".join(answered[key] for key in ("code", "message") if key in answered)
        reason = (f"{function} failed during {phase}: {cause}" if cause
                  else f"{function} failed during {phase} (exit {exit_code})")
    if not reason:
        reason = (f"command failed during {phase} at line {line} (exit {exit_code})" if line
                  else f"Compose execution failed during {phase} (exit {exit_code})")
    record: dict[str, Any] = {
        "phase": phase, "outcome": "infra_failed", "error": reason, "exit_code": exit_code, "attempt": attempt,
    }
    if function:
        record.update(answered, function=function)
    if earlier:
        record["earlier_attempts"] = earlier
    return json.loads(redact_text(json.dumps(record), credentials))


def reserved_credential_path(name: str) -> bool:
    """A file or folder name that holds credentials wherever it appears."""
    return (name == ".env" or name.startswith(".env.") or name.endswith(".env")
            or name in {"secrets", ".aws", ".ssh", ".gnupg"})


def _package_files(root: Path) -> tuple[list[dict[str, Any]], list[str]]:
    """Hash regular files without ever traversing or dereferencing symlinks.
    Reserved credential paths are listed apart, never read nor entered."""
    if root.is_symlink():
        raise ValueError(f"artifact root must not be a symlink: {root}")
    resolved_root = root.resolve(strict=True)
    files: list[dict[str, Any]] = []
    reserved: list[str] = []
    for path in sorted(root.rglob("*")):
        relative = path.relative_to(root).as_posix()
        if any(relative.startswith(f"{folder}/") for folder in reserved):
            continue
        if path.is_symlink():
            raise ValueError(f"artifact tree contains symlink: {relative}")
        if reserved_credential_path(path.name):
            reserved.append(relative)
            continue
        if not path.is_file() or path.name == "bundle-manifest.json":
            continue
        resolved = path.resolve(strict=True)
        try:
            resolved.relative_to(resolved_root)
        except ValueError as error:
            raise ValueError(f"artifact escapes root: {relative}") from error
        payload = path.read_bytes()
        files.append(
            {
                "path": relative,
                "sha256": f"sha256:{hashlib.sha256(payload).hexdigest()}",
                "size_bytes": len(payload),
            }
        )
    return files, reserved


def package_bundle(
    root: Path,
    contract: dict[str, Any],
    workflow: dict[str, Any],
    credentials: dict[str, str] | None = None,
) -> dict[str, Any]:
    """Check the tree and look for the credentials the phase received in it
    (see `redact_tree`), then hash it: the digests are of what is uploaded.

    A file that holds one of them outside the launcher's logs, or a path
    reserved for credentials, is withheld: removed from the tree, so it is
    never uploaded, and listed in `withheld` by path and reason (the names
    found, never a value or a digest of it). The rest of the group's evidence
    is packaged and its runs are reported as they are. Neither Release
    Control nor the Console reads `withheld` yet: a deliverable or other
    reference to a withheld file fails their integrity check closed (the
    evidence shows as unavailable), as a missing file would."""
    import shutil

    files, reserved = _package_files(root)
    redaction, bound = redact_tree(root, [entry["path"] for entry in files], credentials or {})
    withheld = sorted(
        [{"path": path, "withheld": "credential", "reason": "reserved credential path"} for path in reserved]
        + [{"path": path, "withheld": "credential", "reason": "holds " + ", ".join(names)}
           for path, names in bound.items()],
        key=lambda entry: entry["path"],
    )
    for entry in withheld:
        path = root / entry["path"]
        if path.is_dir():
            shutil.rmtree(path)
        else:
            path.unlink()
    if redaction["files"] or withheld:
        files, _ = _package_files(root)
    return {
        "schema": "e2e-observation-bundle",
        "campaign_id": contract["campaign_id"],
        "execution_id": contract["execution_id"],
        "attempt": contract["attempt"],
        "contract_sha256": canonical_sha256(contract),
        "workflow": workflow,
        "terminal_payload": "results.json" if (root / "results.json").is_file() else None,
        "failure_payload": "failure.json" if (root / "failure.json").is_file() else None,
        "files": files,
        "withheld": withheld,
        "redaction": redaction,
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("validate", "digest", "manifest", "groups"):
        command = commands.add_parser(name)
        command.add_argument("--contract", type=Path, required=True)
        if name == "manifest":
            command.add_argument("--output", type=Path, required=True)
    materialize = commands.add_parser("materialize")
    materialize.add_argument("--contract", type=Path, required=True)
    materialize.add_argument("--catalog", type=Path, required=True)
    materialize.add_argument("--workers", type=Path)
    materialize.add_argument("--namespace")
    materialize.add_argument("--output", type=Path, required=True)
    materialize.add_argument("--group-id")
    roots = commands.add_parser("roots")
    roots.add_argument("--compose", type=Path, required=True)
    roots.add_argument("--dependencies", action="store_true", help="only the workers another declared one starts after")
    locked_workers = commands.add_parser("locked-workers")
    locked_workers.add_argument("--lock", type=Path, required=True)
    project = commands.add_parser("project")
    project.add_argument("--contract", type=Path, required=True)
    project.add_argument("--group-id", help="omit to scaffold the stack the whole suite shares")
    project.add_argument("--assemble", action="store_true", help="the stack the execution assembles once")
    project.add_argument("--namespace", required=True)
    project.add_argument("--data-dir", type=Path, required=True)
    project.add_argument("--env-file", type=Path)
    project.add_argument("--environment", action="append", default=[])
    project.add_argument("--output", type=Path, required=True)
    project.add_argument("--template-compose", type=Path)
    project.add_argument("--local-source-root", type=Path,
                         help="original non-template manifest directory, for explicit relative local worker sources")
    project.add_argument("--profile-root", type=Path)
    project.add_argument("--template-package", action="append", default=[])
    project.add_argument("--engine-config", type=Path)
    project.add_argument("--engine-port", type=int, default=49134)
    project.add_argument("--subject-deny", action="append", default=[],
                         help="a directory the subject's shell must not read; naming one confines it")
    project.add_argument("--subject-allow", action="append", default=[],
                         help="a path inside a denied directory the subject's shell still reads")
    project.add_argument("--subject-report", type=Path, help="where the confined shell records what it closed")
    project.add_argument("--subject-home", help="the folder a confined session works in when its test names none")
    evidence = commands.add_parser("compose-evidence")
    evidence.add_argument("--contract", type=Path, required=True)
    evidence.add_argument("--compose", type=Path, required=True)
    evidence.add_argument("--namespace", required=True)
    for name in ("add", "up", "status", "down", "workers", "process-before", "process-during", "process-after"):
        evidence.add_argument(f"--{name}", type=Path, required=True)
    evidence.add_argument("--output", type=Path, required=True)
    package = commands.add_parser("package")
    package.add_argument("--root", type=Path, required=True)
    package.add_argument("--contract", type=Path, required=True)
    package.add_argument("--workflow", required=True)
    package.add_argument("--output", type=Path, required=True)
    package.add_argument("--credentials", type=Path,
                         help="an env file of the credentials the phase received, redacted out of the tree")
    stack_env = commands.add_parser(
        "credentials-env", help="the vault's staging file: every credential the group received and the stack does not withhold")
    stack_env.add_argument("--contract", type=Path, required=True)
    stack_env.add_argument("--output", type=Path, required=True)
    scope = commands.add_parser("scope-credentials",
                                help="give the containers Compose added their credentials, and no other, "
                                     "and the browser it added its prompt guidance off")
    scope.add_argument("--contract", type=Path, required=True)
    scope.add_argument("--compose", type=Path, required=True)
    scope.add_argument("--env-file", type=Path, required=True)
    grants = commands.add_parser("vault-grants",
                                 help="the secrets::import requests the stack's references need, one per line")
    grants.add_argument("--contract", type=Path, required=True)
    grants.add_argument("--compose", type=Path, required=True)
    grants.add_argument("--env-file", type=Path, required=True)
    handoff = commands.add_parser(
        "credentials-handoff", help="write what the group received to a private file; print the names to unset")
    handoff.add_argument("--output", type=Path, required=True)
    copies = commands.add_parser(
        "check-readable-copies", help="find received values in process environments, command lines and files")
    copies.add_argument("--root", type=Path, action="append", default=[])
    copies.add_argument("--accept", type=Path, action="append", default=[])
    copies.add_argument("--output", type=Path, required=True)
    credentials_file = commands.add_parser(
        "credentials-file", help="a private env file of the catalog's credentials this environment sets")
    credentials_file.add_argument("--output", type=Path, required=True)
    login = commands.add_parser("subscription-login")
    login.add_argument("--contract", type=Path, required=True)
    login.add_argument("--root", type=Path, required=True)
    login.add_argument("--evidence", type=Path, required=True)
    layout = commands.add_parser("validate-layout")
    layout.add_argument("--artifact-root", type=Path, required=True)
    layout.add_argument("--runtime-root", type=Path, required=True)
    layout.add_argument("--allowed-root", type=Path, required=True)
    layout.add_argument("--compose", type=Path)
    export = commands.add_parser("export-compose")
    export.add_argument("--compose", type=Path, required=True)
    export.add_argument("--runtime-root", type=Path, required=True)
    export.add_argument("--artifact-root", type=Path, required=True)
    export.add_argument("--allowed-root", type=Path, required=True)
    export.add_argument("--final", action="store_true")
    export_kits = commands.add_parser("export-kit-assets")
    export_kits.add_argument("--project-root", type=Path, required=True)
    export_kits.add_argument("--output-root", type=Path, required=True)
    restore_kits = commands.add_parser("restore-kit-assets")
    restore_kits.add_argument("--contract", type=Path, required=True)
    restore_kits.add_argument("--source-root", type=Path, required=True)
    restore_kits.add_argument("--project-root", type=Path, required=True)
    path_kit_install = commands.add_parser("install-path-kit")
    path_kit_install.add_argument("--project-root", type=Path, required=True)
    path_kit_install.add_argument("--directory", type=Path, required=True)
    path_kit_install.add_argument("--requested", help="the commit: entry the directory was fetched for")
    path_kit_install.add_argument("--compose-lock", type=Path, help="the stack's worker-compose.lock the kit's workers must be in")
    kit_profiles = commands.add_parser("kit-agent-ids")
    kit_profiles.add_argument("--lock", type=Path, required=True)
    kit_profiles.add_argument("--selected")
    preserve_workers = commands.add_parser("assert-lock-preserves-workers")
    preserve_workers.add_argument("--before", type=Path, required=True)
    preserve_workers.add_argument("--after", type=Path, required=True)
    configure_profiles = commands.add_parser("configure-profile-root")
    configure_profiles.add_argument("--compose", type=Path, required=True)
    configure_profiles.add_argument("--profile-root", type=Path, required=True)
    configure_profiles.add_argument("--namespace", required=True)
    configure_profiles.add_argument("--clear", action="store_true")
    failure = commands.add_parser("failure", help="a group's failure.json")
    failure.add_argument("--output", type=Path, required=True)
    failure.add_argument("--phase", required=True)
    failure.add_argument("--exit-code", type=int, required=True)
    failure.add_argument("--attempt", type=int, default=1)
    failure.add_argument("--reason")
    failure.add_argument("--line", type=int)
    failure.add_argument("--iii-function", help="the iii call that failed")
    failure.add_argument("--iii-stderr", type=Path, help="what that call printed on stderr")
    failure.add_argument("--earlier", type=Path, action="append", default=[],
                         help="the failure.json of an earlier attempt")
    args = parser.parse_args()

    try:
        if args.command == "failure":
            # Whatever else went wrong, the group's failure is recorded.
            stderr = args.iii_stderr.read_text(errors="replace") if args.iii_stderr and args.iii_stderr.is_file() else ""
            earlier = []
            for path in args.earlier:
                try:
                    earlier.append(load_object(path, "earlier failure"))
                except (ValueError, OSError):
                    earlier.append({"unreadable": path.name})
            record = failure_record(args.phase, args.exit_code, args.attempt, args.reason, args.line,
                                    args.iii_function, stderr, earlier, launcher_credentials(os.environ))
            args.output.write_text(json.dumps(record, indent=2) + "\n")
            return 0
        if args.command == "export-compose":
            export_compose_files(args.compose, args.runtime_root, args.artifact_root, args.allowed_root, args.final)
            return 0
        if args.command == "export-kit-assets":
            kit_assets(args.project_root, args.output_root)
            return 0
        if args.command == "install-path-kit":
            install_path_kit(args.project_root, args.directory, args.requested, args.compose_lock)
            return 0
        if args.command == "kit-agent-ids":
            print("\n".join(kit_agent_ids(args.lock, args.selected)))
            return 0
        if args.command == "assert-lock-preserves-workers":
            assert_lock_preserves_workers(args.before, args.after)
            return 0
        if args.command == "locked-workers":
            print(json.dumps(locked_registry_workers(args.lock)))
            return 0
        if args.command == "configure-profile-root":
            import yaml

            text = args.compose.read_text()
            manifest = load_yaml(text)
            if args.clear:
                clear_directory_profile_root(manifest)
            else:
                configure_directory_profile_root(manifest, args.profile_root, args.namespace)
            # This rewrite drops Compose's markers, the only sign of the runner's browser.
            quiet_browser(manifest.get("containers") or {}, compose_added(text))
            args.compose.write_text(yaml.safe_dump(manifest, sort_keys=False))
            return 0
        if args.command == "scope-credentials":
            import yaml

            text = args.compose.read_text()
            manifest = load_yaml(text)
            changed = [*scope_credentials(manifest["containers"], str(args.env_file),
                                          package_identity(load_object(args.contract, "contract"))),
                       *quiet_browser(manifest["containers"], compose_added(text))]
            if changed:
                args.compose.write_text(yaml.safe_dump(manifest, sort_keys=False))
                print("\n".join(changed))
            return 0
        if args.command == "vault-grants":
            # A name and the source the secrets worker re-reads it from: no value travels.
            grants = vault_grants(load_yaml(args.compose.read_text())["containers"],
                                  package_identity(load_object(args.contract, "contract")),
                                  read_env_file(args.env_file).keys())
            for name, consumers in grants.items():
                print(json.dumps({"name": name, "source": "dotenv", "consumers": consumers}))
            return 0
        if args.command == "credentials-handoff":
            values = received_credentials(os.environ)
            write_private(args.output, values)
            # Any catalog name goes too, received or not, and a received name no env file can carry.
            listed = set(os.environ.get("HARNESS_E2E_CREDENTIALS", "").split()) | credential_catalog()[1]
            print("\n".join(sorted(values.keys() | (listed & os.environ.keys()))))
            return 0
        if args.command == "check-readable-copies":
            handoff = os.environ.get("HARNESS_E2E_CREDENTIALS_FILE")
            if handoff and not Path(handoff).is_file():
                raise ValueError("the credentials handoff file is gone: the values to look for are unknown")
            report = readable_credential_copies(launcher_credentials(os.environ), args.root, args.accept)
            args.output.write_text(json.dumps(report, indent=2) + "\n")
            for name in report["too_short"]:
                print(f"::warning::{name} is shorter than {REDACTION_MIN_LENGTH} characters: "
                      "no copy of it is looked for", file=sys.stderr)
            for hit in report["found"]:
                print(f"{hit['where']} {hit['name']}", file=sys.stderr)
            return 1 if report["found"] else 0
        if args.command == "validate-layout":
            validate_runtime_layout(args.artifact_root, args.runtime_root, args.allowed_root, args.compose)
            return 0
        if args.command == "roots":
            # The declaration answers this one; there is no contract to read.
            for root in (project_dependencies if args.dependencies else project_roots)(args.compose):
                print(root)
            return 0
        if args.command == "credentials-file":
            values = catalog_credentials(os.environ)
            write_private(args.output, values)
            print("provider credentials: " + (", ".join(values) or "none"))
            return 0
        contract = validate_contract(load_object(args.contract, "contract"))
        if args.command == "restore-kit-assets":
            restore_kit_assets(contract, args.source_root, args.project_root)
            return 0
        if args.command == "validate":
            print(canonical(contract))
        elif args.command == "digest":
            print(canonical_sha256(contract))
        elif args.command == "groups":
            for group in contract["suite"]["groups"]:
                print(group["id"])
        elif args.command == "manifest":
            args.output.write_text(json.dumps(campaign_manifest(contract), indent=2) + "\n")
        elif args.command == "materialize":
            installed = built_versions(observed_versions(
                load_object(args.workers, "engine workers"), args.namespace
            ), contract) if args.workers else {}
            request = materialize_request(
                contract, load_object(args.catalog, "scenario catalog"),
                group_id=args.group_id, installed=installed,
            )
            args.output.write_text(json.dumps(request, indent=2, sort_keys=True) + "\n")
        elif args.command == "project":
            try:
                import yaml
            except ImportError as error:  # pragma: no cover - CI installs PyYAML explicitly.
                raise ValueError("PyYAML is required to create the iii project scaffold") from error
            template = load_yaml(args.template_compose.read_text()) if args.template_compose else None
            confinement = None
            if args.subject_deny:
                confinement = ["python3", str(Path(__file__).resolve().with_name("confine_subject.py"))]
                confinement += [word for path in args.subject_deny for word in ("--deny", path)]
                confinement += [word for path in args.subject_allow for word in ("--allow", path)]
                if args.subject_report:
                    confinement += ["--report", str(args.subject_report)]
            manifest = project_scaffold(
                contract,
                args.namespace,
                args.data_dir,
                str(args.env_file) if args.env_file else None,
                assignments(args.environment, "environment"),
                template,
                assignments(args.template_package, "template-package"),
                args.profile_root,
                args.group_id,
                args.assemble,
                confinement,
                args.subject_home,
            )
            if args.local_source_root and template is None:
                stage_relative_workers(manifest, args.local_source_root, args.output.parent)
            if "engine" in manifest:
                manifest["engine"]["url"] = f"ws://127.0.0.1:{args.engine_port}"
            args.output.write_text(yaml.safe_dump(manifest, sort_keys=False))
            lock = contract["runtime"].get("lock")
            if lock and template is None:
                # Beside the compose file, where `compose::up` reads it, and
                # only for what this group declares: frozen, Compose refuses a
                # lock entry the file no longer names.
                kept = manifest["containers"]
                lock = {
                    **lock,
                    "containers": {name: entry for name, entry in lock["containers"].items() if name in kept},
                    **({"graphs": {root: [node for node in nodes if node in kept]
                                   for root, nodes in lock["graphs"].items() if root in kept}}
                       if lock.get("graphs") else {}),
                }
                (args.output.parent / "worker-compose.lock").write_text(yaml.safe_dump(lock, sort_keys=False))
            if args.engine_config:
                args.engine_config.write_text(yaml.safe_dump(project_engine_config(manifest, args.engine_port), sort_keys=False))
        elif args.command == "subscription-login":
            # The token comes from the handoff file, never the command line.
            delivered = subscription_login(contract, {**os.environ, **launcher_credentials(os.environ)},
                                           args.root, time.time())
            if delivered:
                assignment, evidence = delivered
                args.evidence.write_text(json.dumps(evidence, indent=2, sort_keys=True) + "\n")
                print(assignment)
        elif args.command == "credentials-env":
            withheld = withheld_credentials(contract)
            values = {name: value for name, value in launcher_credentials(os.environ).items() if name not in withheld}
            write_private(args.output, values)
            # Said out loud; the group still runs.
            provider = contract["suite"]["subject"]["provider"]
            key = credential_catalog()[0].get(provider)
            if key and key not in values:
                why = "is withheld by the stack" if key in withheld else "is not set"
                print(f"[WARN] {key} {why}; provider-{provider} starts without a credential", file=sys.stderr)
        elif args.command == "compose-evidence":
            manifest = compose_evidence(
                contract,
                args.compose,
                args.namespace,
                {name: load_object(getattr(args, name), f"compose {name}") for name in ("add", "up", "status", "down")},
                load_object(args.workers, "engine workers"),
                {
                    "before": json.loads(args.process_before.read_text()),
                    "during": json.loads(args.process_during.read_text()),
                    "after": json.loads(args.process_after.read_text()),
                },
            )
            args.output.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
        else:
            workflow = json.loads(args.workflow)
            if not isinstance(workflow, dict):
                raise ValueError("workflow must be a JSON object")
            credentials = received_credentials(os.environ, args.credentials)
            manifest = package_bundle(args.root, contract, workflow, credentials)
            for entry in manifest["withheld"]:
                print(f"::warning::withheld {entry['path']} from the evidence: {entry['reason']}")
            for name in manifest["redaction"]["too_short"]:
                print(f"::warning::{name} is shorter than {REDACTION_MIN_LENGTH} characters: "
                      "the evidence is not checked for it")
            args.output.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
        return 0
    except (ValueError, json.JSONDecodeError, OSError) as error:
        print(f"error: {error}")
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
