#!/usr/bin/env python3
"""Turn one dispatch into the contracts every group of the execution runs.

A dispatch names a suite (what to test), a stack (where), a model and, when
wanted, an agent profile (with whom), plus the Release Control execution the
reports go to. Everything else is resolved here, once for the whole execution:

    dispatch   the inputs as one execution: `execution.json`, the requested
               `stack.yaml`, and `plan.json`, the plan shape older Console
               imports and `report_execution.py` read.
    slots      the materialized suite cut down to the slots the dispatch
               re-runs, when it names some; numbered as the whole suite is.
    runtime    `iii: latest` becomes the newest iii release candidate, with
               its archive digest, a template one commit, every container
               pinned to a `commit:` its repository, folder, full commit and
               the dependency graph of its newest release, each fixture
               repository that follows a branch the commit at its head, and
               each `commit:` kit's agents and skills fetched from its commit.
    commits    each of those built at its commit, once per (repository,
               commit, folder) in a build cache, and declared as the
               path:// worker it is now, with what a package would have
               brought: its dependencies, default config and env.
    runner     the `harness-e2e` the stack declares, resolved by Compose and
               pinned in the stack, so the suite is materialized by the very
               runner every group runs. Prints that binary's path.
    contracts  one contract per materialized campaign and the group matrix.
    lock       the stack as Compose assembled it once, with its
               worker-compose.lock, into every contract. Each group starts it
               frozen, so all of them run the same versions.
    runner-binary  the runner a lock resolved, for the finalizer's aggregate.
    failure    why preparation failed, from what scripts/run_in_image.sh kept
               of its steps: the step that failed and the error iii printed.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
from exact_stack_campaign import (  # noqa: E402
    TEST_WORKERS,
    compose_added,
    kit_skills,
    load_yaml,
    merged,
    package_identity,
    quiet_browser,
    worker_name,
)
from report_execution import round_offset  # noqa: E402


ROOT = Path(__file__).resolve().parents[1]
STACKS = ROOT / "stacks"
#: The key each provider reads, and the other credentials workers read.
CREDENTIAL_CATALOG = ROOT / "config" / "provider-credentials.json"
GITHUB_API_URL = os.environ.get("GITHUB_API_URL", "https://api.github.com")
REGISTRY_URL = "https://api.workers.iii.dev"
III_REPOSITORY = "iii-hq/iii"
TEMPLATES_REPOSITORY = "iii-hq/templates"

CONTRACT_SCHEMA = "rc-e2e/v2"
CLI_TARGET = "x86_64-unknown-linux-gnu"
CLI_ASSET = f"iii-{CLI_TARGET}.tar.gz"
#: What Compose boots a VM worker with, from the CLI's own release; the
#: installer puts them beside iii, the worker for glibc and the init static.
CLI_COMPANIONS = (f"iii-worker-{CLI_TARGET}.tar.gz", "iii-init-x86_64-unknown-linux-musl.tar.gz")
#: Stack keys the executor reads; the rest of a stack is the Compose project.
EXECUTOR_KEYS = ("iii", "template", "kits", "agent_profile", "withhold_credentials")
#: The runner executing the scenarios inside the declared stack.
RUNNER = "harness-e2e"
#: A release candidate tag of iii-hq/iii, as Release Control's release grammar reads one.
RELEASE_CANDIDATE = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)-rc\.([1-9]\d*)$")
SHA256 = re.compile(r"^(?:sha256:)?[0-9a-f]{64}$")
#: What a stack may write as `commit:`, short or full.
COMMIT = re.compile(r"^[0-9a-f]{4,40}$")
KIT = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*/[A-Za-z0-9][A-Za-z0-9._-]*(?:@\S+)?$")
#: A kit at a commit: `commit:<owner>/<repository>/<folder>@<full sha>`.
COMMIT_KIT = re.compile(r"^commit:([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/([A-Za-z0-9_./-]+)@([0-9a-f]{40})$")
#: Where `commit:` kits are fetched from; a test points it at local repositories.
GIT_URL = "https://github.com"
#: Where the Registry points a release: the repository it was built from.
RELEASE_ASSET = re.compile(r"^https://github\.com/([^/]+/[^/]+)/releases/download/")
#: A pinned container's keys that only say where its commit is.
PIN_KEYS = ("version", "commit", "repository", "path")
#: The fixture repositories groups check out at the head of a branch, by the
#: name the reports give them: the repository, the branch (HEAD: its default),
#: the groups that check it out (scripts/executor.sh) and the commit they fall
#: back to when the head does not resolve (None: the branch head, unnamed).
#: The Kanban pin carries a catalog byte-identical to
#: src/scenarios/kanban/catalog.json (scripts/check_kanban_catalog.py).
FIXTURES = {
    "kanban-e2e-fixture": ("iii-hq/kanban-e2e-fixture", "main", "case-kanban-",
                           "de7bb56cf79dddcf6fbb93ea1f0350f7620d1de6"),
    "e2e-fixture": ("iii-hq/e2e-fixture", "HEAD", "case-registry-", None),
}


class ResolutionError(RuntimeError):
    """A dispatch the execution cannot be assembled from."""


def canonical(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), sort_keys=True)


def get_json(url: str, token: str | None = None, body: Any = None) -> Any:
    """The JSON `url` answers; POSTed `body` when there is one."""
    headers = {"Accept": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    request = urllib.request.Request(url, data=data, headers=headers)
    # Only load shedding and gateway faults are worth another call; every other
    # answer is the service's considered one about this exact question.
    last: Exception | None = None
    for attempt in range(3):
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                return json.loads(response.read().decode())
        except urllib.error.HTTPError as error:
            if error.code != 429 and error.code < 500:
                raise ResolutionError(f"{url} answered HTTP {error.code}") from error
            last = error
        except (OSError, ValueError) as error:
            last = error
        time.sleep(0.5 * (attempt + 1))
    raise ResolutionError(f"{url} did not answer: {last}")


# ---------------------------------------------------------------------------
# Dispatch
# ---------------------------------------------------------------------------


def load_stack(value: str) -> tuple[str, dict[str, Any]]:
    """A stack by name (`stacks/<name>.yaml`) or stated as YAML."""
    value = value.strip() or "default"
    if re.fullmatch(r"[A-Za-z0-9._-]+", value):
        name, stack = value, load_yaml((STACKS / f"{value}.yaml").read_text())
    else:
        name, stack = "inline", load_yaml(value)
    if not isinstance(stack, dict):
        raise ResolutionError("stack must name a file in stacks/ or be a YAML mapping")
    return name, stack


def compose_of(stack: dict[str, Any]) -> dict[str, Any]:
    """The Compose project a stack declares, without the executor's keys."""
    return {key: value for key, value in stack.items() if key not in EXECUTOR_KEYS}


def stack_withheld(stack: dict[str, Any]) -> list[str]:
    """The credentials a stack runs without. Only names the catalog lists: a
    misspelt one would hand the key over without a word."""
    names = stack.get("withhold_credentials")
    names = [] if names is None else names
    catalog = json.loads(CREDENTIAL_CATALOG.read_text())
    known = {*catalog["providers"].values(), *catalog["others"], *catalog.get("subscriptions", {}).values()}
    if not isinstance(names, list) or not all(isinstance(name, str) for name in names):
        raise ResolutionError("withhold_credentials must be a list of credential names")
    if unknown := sorted(set(names) - known):
        raise ResolutionError(f"withhold_credentials names {', '.join(unknown)}, not in config/provider-credentials.json")
    return sorted(set(names))


def read_slots(value: str) -> list[dict[str, Any]] | None:
    """The slots a dispatch re-runs, `[{"scenario_id": ..., "repetition": n}]`
    (other keys are ignored); None when it names none."""
    if not value.strip():
        return None
    try:
        slots = json.loads(value)
    except ValueError as error:
        raise ResolutionError(f"slots is not JSON: {error}") from error
    if not isinstance(slots, list) or not slots or not all(
        isinstance(slot, dict)
        and isinstance(slot.get("scenario_id"), str) and slot["scenario_id"]
        and type(slot.get("repetition")) is int and slot["repetition"] >= 0
        for slot in slots
    ):
        raise ResolutionError('slots must be a JSON list of {"scenario_id": "<id>", "repetition": <n from 0>}')
    return [{"scenario_id": slot["scenario_id"], "repetition": slot["repetition"]} for slot in slots]


def select_slots(snapshot: dict[str, Any], slots: list[dict[str, Any]]) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    """The materialized suite cut down to the groups that run `slots`, and
    the slots none of its groups runs.

    A slot's repetition is the one the reports give its run: the campaign's
    place in the suite times its group's runs, plus the run
    (report_execution.round_offset). So every campaign keeps its place, one
    left without a group too, and the re-run reports each slot under the
    shard and slot id it had. A group runs whole: a scenario paired with
    another needs it, and a group's runs are one invocation.
    """
    wanted = {(slot["scenario_id"], slot["repetition"]) for slot in slots}
    found: set[tuple[str, int]] = set()
    campaigns = []
    for campaign in snapshot.get("campaigns") or []:
        groups = []
        for group in campaign.get("groups") or []:
            offset = round_offset(snapshot, campaign.get("campaign_id"), group.get("id"))
            runs = group["runs"] if isinstance(group.get("runs"), int) and group["runs"] > 0 else 1
            covered = {(scenario, offset + run) for scenario in group.get("scenarios") or [] for run in range(runs)}
            if covered & wanted:
                groups.append(group)
                found |= covered & wanted
        campaigns.append({**campaign, "groups": groups})
    planned = sum(len(group.get("scenarios") or []) * (group.get("runs") or 1)
                  for campaign in campaigns for group in campaign["groups"])
    budget = {**snapshot["budget"], "scenario_runs": planned, "planned_runs": planned} if snapshot.get("budget") else None
    selected = {**snapshot, "campaigns": campaigns, **({"budget": budget} if budget else {})}
    return selected, [slot for slot in slots if (slot["scenario_id"], slot["repetition"]) not in found]


def path_kit(entry: str) -> str:
    """`path:<directory>` with environment variables expanded, checked to be a kit."""
    expanded = os.path.expandvars(entry[len("path:"):])
    if re.search(r"\$\{?\w", expanded):
        raise ResolutionError(f"kit {entry} uses an unset environment variable")
    directory = Path(expanded)
    if not directory.is_absolute():
        raise ResolutionError(f"kit {entry} must be an absolute directory")
    if not (directory / "iii.kit.yaml").is_file() or not any((directory / "agents").glob("*.md")):
        raise ResolutionError(f"kit directory {directory} needs iii.kit.yaml and agents/*.md")
    return f"path:{directory}"


def commit_kit(entry: str) -> str:
    """`commit:<owner>/<repository>/<folder>@<full sha>`, its folder inside the repository."""
    match = COMMIT_KIT.fullmatch(entry)
    if not match or any(part in ("", ".", "..") for part in f"{match[1]}/{match[2]}".split("/")):
        raise ResolutionError(f"kit {entry} must be commit:<owner>/<repository>/<folder>@<full commit sha>")
    return entry


def kit_source(contract_dir: Path, entry: str) -> Path:
    """Where a `commit:` kit's files are fetched to, inside the contract."""
    repository, folder, commit = COMMIT_KIT.fullmatch(entry).groups()
    return contract_dir / "kit-sources" / commit / repository / folder


def stack_kits(stack: dict[str, Any]) -> list[str]:
    """Kits the stack installs: Registry ones through Directory, `path:` ones
    from disk, `commit:` ones from their commit (fetch_commit_kits)."""
    kits = stack.get("kits") or []
    if not isinstance(kits, list) or any(
        not isinstance(kit, str) or not (kit.startswith(("path:", "commit:")) or KIT.fullmatch(kit)) for kit in kits
    ):
        raise ResolutionError("stack kits must be an array of <author>/<kit>[@version|tag|range], path:<directory> "
                              "or commit:<owner>/<repository>/<folder>@<sha>")
    kits = [path_kit(kit) if kit.startswith("path:") else commit_kit(kit) if kit.startswith("commit:") else kit
            for kit in kits]
    if len(kits) != len(set(kits)):
        raise ResolutionError("stack kits must be unique")
    return kits


def fetch_commit_kits(kits: list[str], contract_dir: Path) -> None:
    """Each `commit:` kit's iii.kit.yaml, agents/*.md and skills/**/*.md at its
    commit, into kit_source. Blobless and anonymous: a kit's prompts, not the
    whole tree, and the token never leaves for a fetch it does not need."""
    environment = {key: value for key, value in os.environ.items() if key != "GITHUB_TOKEN"}
    for kit in kits:
        if not kit.startswith("commit:"):
            continue
        repository, folder, commit = COMMIT_KIT.fullmatch(kit).groups()
        destination = kit_source(contract_dir, kit)
        # Written last: a fetch cut short is fetched again.
        if (destination / "iii.kit.yaml").exists():
            continue
        with tempfile.TemporaryDirectory(prefix="harness-e2e-kit-") as scratch:
            for command in (["init", "-q"], ["remote", "add", "origin", f"{GIT_URL}/{repository}.git"],
                            ["fetch", "-q", "--depth", "1", "--filter=blob:none", "origin", commit],
                            ["checkout", "-q", "FETCH_HEAD", "--", folder]):
                subprocess.run(["git", "-C", scratch, *command], env=environment, check=True, stdout=sys.stderr)
            source = Path(scratch) / folder
            # A symlinked folder on the way would read files from outside the fetched tree.
            if source.resolve() != Path(scratch).resolve() / folder or (source / "agents").is_symlink():
                raise ResolutionError(f"{repository}@{commit[:12]} {folder}: the kit's folders must not be symlinks")
            agents = sorted((source / "agents").glob("*.md"))
            if not (source / "iii.kit.yaml").exists() or not agents:
                raise ResolutionError(f"{repository}@{commit[:12]} has no kit in {folder}: "
                                      "it needs iii.kit.yaml and agents/*.md")
            try:
                skills = kit_skills(source)
            except ValueError as error:
                raise ResolutionError(f"{repository}@{commit[:12]} {folder}: {error}") from error
            if any(path.is_symlink() for path in (source / "iii.kit.yaml", *agents)):
                raise ResolutionError(f"{repository}@{commit[:12]} {folder}: kit files must be regular files")
            (destination / "agents").mkdir(parents=True, exist_ok=True)
            for agent in agents:
                shutil.copy2(agent, destination / "agents")
            for skill in skills:
                target = destination / skill.relative_to(source)
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(skill, target)
            # Whole or absent: it is what says the fetch completed.
            shutil.copy2(source / "iii.kit.yaml", destination / "iii.kit.yaml.part")
            os.replace(destination / "iii.kit.yaml.part", destination / "iii.kit.yaml")


def read_dispatch(inputs: dict[str, str]) -> dict[str, Any]:
    """The execution a dispatch asks for."""
    suite = (inputs.get("suite") or "").strip()
    stack_name, stack = load_stack(inputs.get("stack") or "default")
    execution = {
        "execution_id": (inputs.get("execution_id") or "").strip() or None,
        "suite": json.loads(suite) if suite.startswith("{") else suite,
        "stack": stack_name,
        "model": (inputs.get("model") or "").strip(),
        # A stack may name the profile its suite needs, for a dispatch that names none.
        "profile": (inputs.get("profile") or "").strip() or stack.get("agent_profile") or None,
    }
    if slots := read_slots(inputs.get("slots") or ""):
        execution["slots"] = slots
    if not execution["suite"]:
        raise ResolutionError("suite is required: a suite id of config/test-plan.json or one suite as JSON")
    provider, _, model = execution["model"].partition("/")
    if not provider or not model:
        raise ResolutionError("model must be <provider>/<model>")
    suite = execution["suite"]
    # The plan shape older Console imports and the ledger reports read.
    plan = {
        "profile": {"id": suite["id"] if isinstance(suite, dict) else suite},
        "subject": {"provider": provider, "model": model},
        **({"agent_profile": execution["profile"]} if execution["profile"] else {}),
    }
    return {"execution": execution, "stack": stack, "plan": plan}


# ---------------------------------------------------------------------------
# Contracts
# ---------------------------------------------------------------------------


def newest_release_candidate(versions: list[str]) -> str | None:
    """What `iii: latest` means: the newest `X.Y.Z-rc.N` among the `iii/v*`
    tags, the rule Release Control dispatches with
    (`resolveNewestCliReleaseCandidate`). Stable releases and other
    pre-releases are not candidates; candidates order by core, then N."""
    return next(iter(release_candidates(versions)), None)


def release_candidates(versions: list[str]) -> list[str]:
    """Every release candidate among `versions`, newest first."""
    ranked = sorted(
        ((tuple(int(part) for part in match.groups()), version)
         for version in versions
         if (match := RELEASE_CANDIDATE.fullmatch(version))),
        reverse=True,
    )
    return [version for _, version in ranked]


def cli_release(version: str, token: str | None) -> dict[str, Any] | None:
    """iii/v<version>'s archive for the groups, with its digest and the
    companions the release publishes; None while it publishes no archive."""
    release = get_json(f"{GITHUB_API_URL}/repos/{III_REPOSITORY}/releases/tags/iii/v{version}", token=token)
    assets = {asset.get("name"): asset for asset in release.get("assets") or []}
    if CLI_ASSET not in assets:
        return None

    def digest(name: str) -> str:
        value = assets[name].get("digest")
        # The digest is what the groups check the download against.
        if not isinstance(value, str) or not SHA256.fullmatch(value):
            raise ResolutionError(f"iii/v{version} {name} has no SHA-256 digest")
        return value if value.startswith("sha256:") else f"sha256:{value}"

    return {"version": version, "target": CLI_TARGET, "asset": CLI_ASSET, "sha256": digest(CLI_ASSET),
            "companions": [{"asset": name, "sha256": digest(name)} for name in CLI_COMPANIONS if name in assets]}


def resolve_cli(selector: str, token: str | None, skipped: list[dict[str, str]] | None = None) -> dict[str, str]:
    """The iii release every group installs, with its archive's digest.

    `latest` is the newest release candidate that publishes the archive: one
    tagged a moment ago may not have it yet (its release still building, or
    not created). Then an earlier candidate of the same X.Y.Z runs, or the
    candidate right before the newest, never one further back, said out loud;
    each candidate passed over is appended to `skipped`, with why."""
    version = str(selector).strip()
    if version != "latest":
        cli = cli_release(version, token)
        if cli is None:
            raise ResolutionError(f"release iii/v{version} publishes no {CLI_ASSET}")
        return cli
    refs = get_json(f"{GITHUB_API_URL}/repos/{III_REPOSITORY}/git/matching-refs/tags/iii/v", token=token)
    candidates = release_candidates([str(ref.get("ref", "")).removeprefix("refs/tags/iii/v") for ref in refs])
    if not candidates:
        raise ResolutionError(f"{III_REPOSITORY} has no release candidate")
    newest = candidates[0]
    core = RELEASE_CANDIDATE.fullmatch(newest).groups()[:3]
    allowed = [version for index, version in enumerate(candidates)
               if index == 1 or RELEASE_CANDIDATE.fullmatch(version).groups()[:3] == core]
    passed: list[dict[str, str]] = []
    for version in allowed:
        try:
            cli = cli_release(version, token)
            reason = f"publishes no {CLI_ASSET}"
        except ResolutionError as error:
            cause = error.__cause__
            if not (isinstance(cause, urllib.error.HTTPError) and cause.code == 404):
                raise
            cli, reason = None, "has no release yet (HTTP 404)"
        if cli is not None:
            if passed:
                print(f"::warning::iii/v{newest} publishes no {CLI_ASSET} yet; iii: latest runs "
                      f"iii/v{version}, the newest release candidate that does", flush=True)
            if skipped is not None:
                skipped.extend(passed)
            return cli
        passed.append({"version": version, "reason": reason})
    raise ResolutionError(f"iii/v{newest} publishes no {CLI_ASSET}, nor does any candidate that may run in its "
                          f"place ({', '.join('iii/v' + version for version in allowed[1:]) or 'none'})")


def resolve_template(value: Any, token: str | None) -> dict[str, str] | None:
    """`<id>` or `<id>@<revision>` of iii-hq/templates, pinned to one commit.

    Whether the template exists and what it declares, the groups learn from
    `iii project init` on that commit.
    """
    if not value:
        return None
    template_id, _, ref = str(value).partition("@")
    ref = ref or "main"
    revision = get_json(f"{GITHUB_API_URL}/repos/{TEMPLATES_REPOSITORY}/commits/{ref}", token=token).get("sha")
    if not isinstance(revision, str) or not revision:
        raise ResolutionError(f"{TEMPLATES_REPOSITORY}@{ref} did not resolve to a commit")
    return {"id": template_id, "repository": TEMPLATES_REPOSITORY, "ref": ref, "revision": revision}


def resolve_fixtures(token: str | None) -> tuple[dict[str, str], dict[str, dict[str, str]]]:
    """The commit at the head of each fixture repository, resolved once so
    every group starts from the same one and the reports name it, and each
    that did not resolve, with what its groups check out instead: its pinned
    commit, or the branch head when it has none."""
    revisions, fallbacks = {}, {}
    for name, (repository, ref, _, pin) in FIXTURES.items():
        try:
            revisions[name] = str(get_json(f"{GITHUB_API_URL}/repos/{repository}/commits/{ref}", token=token)["sha"])
        except (ResolutionError, KeyError, TypeError) as error:
            if pin:
                revisions[name] = pin
            fallbacks[name] = {"ref": ref, "checked_out": pin or "branch head", "error": str(error)}
            print(f"::warning::{repository}@{ref} did not resolve ({error}); its groups check out "
                  f"{pin or 'the branch head'}", file=sys.stderr)
    return revisions, fallbacks


def release_graph(reference: str, iii_version: str) -> dict[str, Any]:
    """What the Registry resolves `<reference>@latest` to, as `compose::add`
    asks it: every worker of the graph, exact, and who calls whom."""
    host, _, name = reference.rpartition("/")
    url = f"https://{host}/resolve" if host else f"{REGISTRY_URL}/resolve"
    return get_json(url, body={"worker": name, "version": "latest", "target": CLI_TARGET,
                               "iii_version": iii_version})


def resolve_commits(stack: dict[str, Any], token: str | None, iii_version: str) -> dict[str, dict[str, Any]]:
    """Every container the stack pins to a `commit:`, by container name.

    The repository is the one the Registry downloads the worker's newest
    release from, the folder the worker's name there, or the root of a
    repository named after it; `repository:` and `path:` only override. The
    commit resolves to its full sha, and one that does not exist is an error.
    Compose brings none of a path:// worker's dependencies, so that release's
    graph goes with the pin: its versions and edges, engine built-ins left out.
    """
    commits: dict[str, dict[str, Any]] = {}
    for name, container in (stack.get("containers") or {}).items():
        if not isinstance(container, dict) or container.get("commit") in (None, ""):
            continue
        source = str(container.get("worker", ""))
        requested = str(container["commit"]).strip().lower()
        if not source.startswith("package://"):
            raise ResolutionError(f"{name} pins a commit, but only a package:// worker is built from one")
        if not COMMIT.fullmatch(requested):
            raise ResolutionError(f"{name}: commit {requested!r} is not a commit sha")
        worker = worker_name(source)
        graph = release_graph(source.removeprefix("package://"), iii_version)
        nodes = {node["name"]: node for node in graph.get("graph") or [] if isinstance(node, dict)}
        release = nodes.get(worker)
        if release is None:
            raise ResolutionError(f"the Registry has no release of {worker}")
        repository = str(container.get("repository") or "").strip("/")
        if not repository:
            artifact = (release.get("binaries") or {}).get(CLI_TARGET) or {}
            match = RELEASE_ASSET.match(artifact.get("url") or release.get("archive_url") or "")
            if not match:
                raise ResolutionError(f"{worker}'s release names no GitHub repository; state its `repository:`")
            repository = match[1]
        path = container.get("path")
        path = ("" if repository.rsplit("/", 1)[-1] == worker else worker) if path is None else str(path).strip("/")
        if ".." in Path(path).parts:
            raise ResolutionError(f"{name}: path {path!r} leaves the repository")
        try:
            commit = get_json(f"{GITHUB_API_URL}/repos/{repository}/commits/{requested}", token=token).get("sha")
        except ResolutionError as error:
            raise ResolutionError(f"{repository} has no commit {requested} ({error})") from error
        # A branch or tag named like a sha resolves too; only the commit counts.
        if not isinstance(commit, str) or not commit.startswith(requested):
            raise ResolutionError(f"{repository} has no commit {requested}")
        # GitHub serves a fork's commits through the repository it forked, so
        # a commit its default branch never had is said out loud.
        branch = get_json(f"{GITHUB_API_URL}/repos/{repository}", token=token).get("default_branch")
        compared = get_json(f"{GITHUB_API_URL}/repos/{repository}/compare/{branch}...{commit}?per_page=1", token=token)
        on_default_branch = compared.get("status") in ("identical", "behind")
        if not on_default_branch:
            print(f"::warning::{name} pins {repository}@{commit[:12]}, which is not on its default branch "
                  f"{branch}: it may come from a fork", flush=True)
        engine = {node for node, value in nodes.items() if value.get("type") == "engine"}
        commits[name] = {
            "worker": worker,
            "repository": repository,
            "path": path,
            "commit": commit,
            "on_default_branch": on_default_branch,
            "release": {
                "version": release.get("version"),
                "nodes": {node: value["version"] for node, value in nodes.items() if node not in engine},
                "edges": sorted({
                    (edge["from"], edge["to"]) for edge in graph.get("edges") or []
                    if edge["from"] not in engine and edge["to"] not in engine and edge["from"] != edge["to"]
                }),
            },
        }
    return commits


# A pinned commit is compiled for this execution alone, so its release build
# leaves out what only pays off in a binary that ships: link-time
# optimization, and one codegen unit per crate. The optimization level is the
# manifest's. It is the difference between two and six minutes for `harness`.
FAST_RELEASE = {"CARGO_PROFILE_RELEASE_LTO": "off", "CARGO_PROFILE_RELEASE_CODEGEN_UNITS": "16"}
# The first cargo of a repository installs the toolchain its
# rust-toolchain.toml names, and rustup does not take two at once.
TOOLCHAIN = threading.Lock()


def build_worker(pin: dict[str, Any], cache: Path) -> Path:
    """The worker at a pinned commit, built with its own manifest once per
    (repository, commit, folder): a folder of the cache holding the binary
    under `bin/`, its `iii.worker.yaml`, its `config.yaml` if it has one, and
    `build.json`. Fetched anonymously and built without the token, outside
    the cache: a build runs the commit's code. The entry appears whole, by a
    rename; one another build completed first is kept."""
    built = cache / pin["repository"] / pin["commit"] / (pin["path"] or "_root")
    if (built / "build.json").is_file():
        print(f"{pin['worker']} @{pin['commit'][:12]}: built before, from the cache", file=sys.stderr)
        return built
    built.parent.mkdir(parents=True, exist_ok=True)
    # ponytail: an hour is far longer than copying a build takes; what is
    # older is what an interrupted build left.
    for stale in built.parent.glob(".build-*"):
        if time.time() - stale.stat().st_mtime > 3600:
            shutil.rmtree(stale, ignore_errors=True)
    environment = {key: value for key, value in os.environ.items() if key != "GITHUB_TOKEN"} | FAST_RELEASE
    with tempfile.TemporaryDirectory(prefix="harness-e2e-build-") as scratch:
        scratch = Path(scratch)
        source = scratch / "source"
        source.mkdir()
        for command in (["init", "-q"],
                        ["fetch", "-q", "--depth", "1", f"https://github.com/{pin['repository']}.git", pin["commit"]],
                        ["checkout", "-q", "--detach", "FETCH_HEAD"]):
            subprocess.run(["git", "-C", str(source), *command], env=environment, check=True, stdout=sys.stderr)
        folder = source / pin["path"]
        at = f"{pin['repository']}@{pin['commit'][:12]}"
        if not (folder / "iii.worker.yaml").is_file():
            raise ResolutionError(f"{at} has no {pin['path'] or '.'}/iii.worker.yaml")
        manifest = load_yaml((folder / "iii.worker.yaml").read_text()) or {}
        # ponytail: Rust binaries only, what every worker of the Registry is today.
        if manifest.get("language") != "rust":
            raise ResolutionError(f"{pin['worker']} at {at} is not a Rust worker; only those are built from a commit")
        binary = str(manifest.get("bin") or pin["worker"])
        # From the worker's folder, so the repository's rust-toolchain.toml applies.
        with TOOLCHAIN:
            subprocess.run(["rustc", "--version"], cwd=folder, env=environment, check=True, stdout=sys.stderr)
        subprocess.run(
            ["cargo", "build", "--release", "--locked", "--bin", binary,
             "--manifest-path", str(folder / str(manifest.get("manifest") or "Cargo.toml")),
             "--target-dir", str(scratch / "target")],
            cwd=folder, env=environment, check=True, stdout=sys.stderr,
        )
        # Beside the entry, then renamed into place: the cache may be another
        # filesystem, and a reader never sees half an entry.
        staging = Path(tempfile.mkdtemp(dir=built.parent, prefix=".build-"))
        staging.chmod(0o755)
        (staging / "bin").mkdir()
        shutil.copy2(scratch / "target/release" / binary, staging / "bin" / binary)
        for name in ("iii.worker.yaml", "config.yaml"):
            if (folder / name).is_file():
                shutil.copy2(folder / name, staging / name)
        digest = hashlib.sha256((staging / "bin" / binary).read_bytes()).hexdigest()
        (staging / "build.json").write_text(json.dumps({
            "worker": pin["worker"], "repository": pin["repository"], "path": pin["path"],
            "commit": pin["commit"], "bin": binary, "sha256": f"sha256:{digest}",
        }, indent=2) + "\n")
        try:
            staging.rename(built)
        except OSError:
            shutil.rmtree(staging, ignore_errors=True)
            # Another execution built the same commit first: its entry stands.
            if not (built / "build.json").is_file():
                raise
    return built


def build_workers(commits: dict[str, dict[str, Any]], cache: Path) -> dict[str, Path]:
    """Every pinned container's build, two at a time: a worker's last crates
    compile one after the other and leave cores idle. A pin two containers
    share is built once."""
    pins = {(pin["repository"], pin["commit"], pin["path"]): pin for pin in commits.values()}
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        built = dict(zip(pins, pool.map(lambda pin: build_worker(pin, cache), pins.values())))
    return {name: built[pin["repository"], pin["commit"], pin["path"]] for name, pin in commits.items()}


def declare_commits(containers: dict[str, Any], commits: dict[str, dict[str, Any]], folders: dict[str, Path]) -> None:
    """Each pinned container becomes the path:// worker its build is.

    Compose runs a path:// worker as the operator's: without the manifest's
    dependencies, the default config the Registry would ship, or its env, and
    from the worker's folder. So it is declared with that config under the
    stack's own `config_override`, that env under its `environment`, the
    compose file's folder to run in, as a package does, and every dependency
    of the newest release the stack does not declare itself, at that
    release's exact version and edges. Those are recorded on the pin as
    `dependencies`: held, never asked for, so `compose::add` keeps their pins.
    """
    by_package = {
        worker_name(container["worker"]): name for name, container in containers.items()
        if isinstance(container, dict) and str(container.get("worker", "")).startswith("package://")
    }
    for name, pin in commits.items():
        folder = folders[name]
        build = json.loads((folder / "build.json").read_text())
        manifest = load_yaml((folder / "iii.worker.yaml").read_text()) or {}
        shipped = manifest.get("config")
        if shipped is None and (folder / "config.yaml").is_file():
            shipped = load_yaml((folder / "config.yaml").read_text())
        container = {key: value for key, value in containers[name].items() if key not in ("worker", *PIN_KEYS)}
        container["worker"] = f"path://{folder}"
        container["scripts"] = {**(container.get("scripts") or {}),
                                "run": f"exec {shlex.quote(str(folder / 'bin' / build['bin']))}"}
        container.setdefault("working_dir", ".")
        if isinstance(shipped, dict) and shipped:
            container["config_override"] = merged(shipped, container.get("config_override") or {})
        if isinstance(manifest.get("env"), dict) and manifest["env"]:
            container["environment"] = {**manifest["env"], **(container.get("environment") or {})}
        # What a template's own declaration of the worker gets under its values.
        pin["config"] = shipped if isinstance(shipped, dict) else {}
        pin["env"] = manifest["env"] if isinstance(manifest.get("env"), dict) else {}

        edges = [tuple(edge) for edge in pin["release"]["edges"]]

        def needs(node: str) -> list[str]:
            return sorted({by_package.get(to, to) for source, to in edges if source == node})

        reachable, visit = set(), [pin["worker"]]
        while visit:
            node = visit.pop()
            if node not in reachable:
                reachable.add(node)
                visit.extend(to for source, to in edges if source == node)
        held = []
        for dependency in sorted(reachable - {pin["worker"]} - set(by_package)):
            if dependency in containers:
                raise ResolutionError(f"container {dependency} is not the {dependency} worker {pin['worker']} depends on")
            containers[dependency] = {"worker": f"package://{dependency}", "version": pin["release"]["nodes"][dependency]}
            by_package[dependency] = dependency
            held.append(dependency)
        for dependency in held:
            if needs(dependency):
                containers[dependency]["start_after"] = needs(dependency)
        start_after = sorted({*(container.get("start_after") or []), *needs(pin["worker"])})
        if start_after:
            container["start_after"] = start_after
        containers[name] = container
        pin["dependencies"] = held


def download(url: str, sha256: str, destination: Path) -> Path:
    """Fetch `url` and check it against the digest the release or lock states.
    Tried three times, as the groups' `curl --retry 3`; a digest that does not
    match is an answer, not a blip, and is never retried.

    The Registry's CDN (Cloudflare) answers 403 to urllib's own User-Agent
    for an artifact its edge has not cached yet, i.e. a fresh release, so
    the request names itself."""
    destination.parent.mkdir(parents=True, exist_ok=True)
    request = urllib.request.Request(url, headers={"User-Agent": RUNNER})
    for attempt in range(3):
        try:
            with urllib.request.urlopen(request, timeout=300) as response:
                payload = response.read()
            break
        except urllib.error.HTTPError as error:
            if error.code != 429 and error.code < 500 or attempt == 2:
                raise
        except OSError:
            if attempt == 2:
                raise
        time.sleep(5 * (attempt + 1))
    observed = hashlib.sha256(payload).hexdigest()
    if observed != sha256.removeprefix("sha256:"):
        raise ResolutionError(f"{url} does not match its digest {sha256}")
    destination.write_bytes(payload)
    return destination


def install_cli(cli: dict[str, str], work_dir: Path) -> Path:
    archive = download(
        f"https://github.com/{III_REPOSITORY}/releases/download/iii/v{cli['version']}/{cli['asset']}",
        cli["sha256"],
        work_dir / cli["asset"],
    )
    with tarfile.open(archive) as bundle:
        bundle.extractall(work_dir / "bin", filter="data")
    return work_dir / "bin" / "iii"


def runner_declaration(stack: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    """The container that runs `harness-e2e` in a stack, or the one the
    scaffold would add when the stack declares none."""
    for name, container in (stack.get("containers") or {}).items():
        source = str(container.get("worker", ""))
        if source.startswith("package://") and worker_name(source) == RUNNER:
            return name, container
    return RUNNER, {"worker": f"package://{RUNNER}", "version": "latest"}


def fetch_runner(lock: dict[str, Any], work_dir: Path) -> Path:
    """The runner a lock resolved: its Linux artifact, checked against the
    lock's digest and unpacked."""
    entry = next(
        (entry for entry in (lock.get("containers") or {}).values() if worker_name(entry.get("worker", "")) == RUNNER),
        None,
    )
    if entry is None:
        raise ResolutionError(f"the lock resolves no {RUNNER}")
    artifact = entry["resolved"]["artifacts"][CLI_TARGET]
    archive = download(artifact["url"], artifact["sha256"], work_dir / f"{RUNNER}.tar.gz")
    target = work_dir / RUNNER
    with tarfile.open(archive) as bundle:
        bundle.extractall(target, filter="data")
    binary = next((path for path in sorted(target.rglob(RUNNER)) if path.is_file()), None)
    if binary is None:
        raise ResolutionError(f"{artifact['url']} holds no {RUNNER} executable")
    binary.chmod(0o755)
    return binary


def built_runner(contract_dir: Path) -> Path | None:
    """The runner the stack pinned to a commit, as `commits` built it into
    the contract, or None when the stack runs a release of it."""
    execution = contract_dir / "execution.json"
    commits = (json.loads(execution.read_text()).get("commits") or {}) if execution.is_file() else {}
    for name, pin in commits.items():
        if pin["worker"] == RUNNER:
            folder = contract_dir / "workers" / name
            binary = folder / "bin" / json.loads((folder / "build.json").read_text())["bin"]
            # Artifacts lose the executable bit on their way to another job.
            binary.chmod(0o755)
            return binary
    return None


def seal(body: dict[str, Any]) -> dict[str, Any]:
    digest = hashlib.sha256(canonical({**body, "idempotency_key": ""}).encode()).hexdigest()
    return {**body, "idempotency_key": f"rc:e2e:{digest}"}


def suite_groups(campaign: dict[str, Any]) -> list[dict[str, Any]]:
    """A materialized campaign's groups, in the shape the contract states them."""
    return [
        {
            "id": group["id"],
            "execution_kind": group["execution_kind"],
            "runs": group["runs"],
            "technical_retries": group["technical_retries"],
            "scenarios": list(group["scenarios"]),
        }
        for group in campaign.get("groups") or []
    ]


def build_contract(
    campaign: dict[str, Any],
    *,
    execution_key: str,
    snapshot: dict[str, Any],
    execution: dict[str, Any],
    cli: dict[str, str],
    compose: dict[str, Any],
    oidc_audience: str,
    template: dict[str, str] | None = None,
    lock: dict[str, Any] | None = None,
    commits: dict[str, dict[str, Any]] | None = None,
    kits: list[str] | None = None,
    withheld: list[str] | None = None,
) -> dict[str, Any]:
    provider, _, model = execution["model"].partition("/")
    suite = {
        "id": campaign["campaign_id"],
        "label": f"{snapshot['profile']['label']} · {campaign['campaign_id']}",
        "lane": campaign["lane"],
        # Absent: each scenario keeps the canonical seed the suite materialized
        # it with, so the same slot is the same slot across executions.
        "seed": None,
        "subject": {"provider": provider, "model": model},
        "groups": suite_groups(campaign),
    }
    if execution.get("profile"):
        suite["agent_profile"] = execution["profile"]
    if snapshot["profile"].get("specs"):
        # Generated tests travel with the suite to every group's catalog
        # and run request.
        suite["specs"] = snapshot["profile"]["specs"]
    # One stack serves every campaign, and slots may leave each one other tests:
    # whichever contract it is assembled from names them all.
    scenarios = sorted({scenario for item in snapshot.get("campaigns") or [] for group in item.get("groups") or []
                        for scenario in group.get("scenarios") or []})
    runtime: dict[str, Any] = {"cli": cli, "compose": compose, "scenarios": scenarios}
    if template:
        runtime["template"] = template
    if lock:
        runtime["lock"] = lock
    if commits:
        # Which containers are built from a commit and what each one holds:
        # the scaffold knows a path:// worker by it, the launcher asks for
        # none of its dependencies, and the Console names its commit.
        runtime["commits"] = {
            name: {key: pin.get(key) for key in (
                "worker", "repository", "path", "commit", "on_default_branch", "dependencies", "config", "env")}
            for name, pin in commits.items()
        }
    if kits:
        runtime["kits"] = {"requested": kits}
    if withheld:
        runtime["withheld_credentials"] = withheld
    return seal(
        {
            "schema": CONTRACT_SCHEMA,
            "campaign_id": execution_key,
            "execution_id": execution_key,
            "attempt": 1,
            "runtime": runtime,
            "security": {"oidc_audience": oidc_audience},
            "suite": suite,
        }
    )


def stack_versions(lock: dict[str, Any]) -> dict[str, str]:
    """Every worker the lock resolved, by the name it is known by."""
    versions = {}
    for entry in (lock.get("containers") or {}).values():
        name = str(entry.get("worker", "")).removeprefix("package://").rsplit("/", 1)[-1]
        versions[name] = str((entry.get("resolved") or {}).get("version"))
    return dict(sorted(versions.items()))


def stack_commits(commits: dict[str, dict[str, Any]]) -> dict[str, dict[str, Any]]:
    """Every worker built from a commit, by the name it is known by: the
    commit, where it was built from, and whether its default branch has it."""
    return {
        pin["worker"]: {key: pin.get(key) for key in ("commit", "repository", "path", "on_default_branch")}
        for pin in sorted(commits.values(), key=lambda pin: pin["worker"])
    }


def builds_key(commits: dict[str, dict[str, Any]]) -> str | None:
    """The build cache entry of an execution: its pins, whatever the
    containers are named. Only executions pinning the same commits share
    one, so a build can only ever reach its own."""
    pins = sorted(canonical({key: pin[key] for key in ("repository", "commit", "path")}) for pin in commits.values())
    return f"worker-builds-{hashlib.sha256(canonical(pins).encode()).hexdigest()[:32]}" if pins else None


def contract_paths(directory: Path) -> list[Path]:
    return sorted(path for path in (directory / "contracts").glob("*.json") if path.name != "resolution.json")


# ---------------------------------------------------------------------------
# Commands
# ---------------------------------------------------------------------------


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2) + "\n")


def command_dispatch(args: argparse.Namespace) -> None:
    import yaml

    names = ("suite", "stack", "model", "profile", "execution_id", "slots")
    dispatch = read_dispatch({name: os.environ.get(f"DISPATCH_{name.upper()}", "") for name in names})
    write_json(args.contract_dir / "execution.json", dispatch["execution"])
    write_json(args.contract_dir / "plan.json", dispatch["plan"])
    (args.contract_dir / "stack.yaml").write_text(yaml.safe_dump(dispatch["stack"], sort_keys=False))


def command_slots(args: argparse.Namespace) -> None:
    """Cut `suite.json` down to the slots the dispatch re-runs, if it names any."""
    slots = json.loads((args.contract_dir / "execution.json").read_text()).get("slots")
    if not slots:
        return
    path = args.contract_dir / "suite.json"
    selected, missing = select_slots(json.loads(path.read_text()), slots)
    for slot in missing:
        print(f"::warning::the suite has no slot {slot['scenario_id']} repetition {slot['repetition']}; "
              "it is not run", file=sys.stderr)
    if len(missing) == len(slots):
        raise ResolutionError("slots names no slot of the suite")
    write_json(path, selected)


def command_runtime(args: argparse.Namespace) -> None:
    token = os.environ.get("GITHUB_TOKEN") or None
    execution = json.loads((args.contract_dir / "execution.json").read_text())
    stack = load_yaml((args.contract_dir / "stack.yaml").read_text())
    requested = str(stack.get("iii") or "latest")
    skipped: list[dict[str, str]] = []
    cli = resolve_cli(requested, token, skipped)
    commits = resolve_commits(stack, token, cli["version"])
    fetch_commit_kits(stack_kits(stack), args.contract_dir)
    # What was asked, what runs, and every newer candidate passed over and why.
    # FIXTURE_TOKEN reads the private fixture; any token reads the public one.
    fixtures, fixture_fallbacks = resolve_fixtures(os.environ.get("FIXTURE_TOKEN") or token)
    execution.update(iii=cli["version"], cli=cli,
                     iii_resolution={"requested": requested, "resolved": cli["version"], "skipped": skipped},
                     template=resolve_template(stack.get("template"), token),
                     commits=commits, builds=builds_key(commits), fixtures=fixtures,
                     fixture_fallbacks=fixture_fallbacks)
    write_json(args.contract_dir / "execution.json", execution)


def command_commits(args: argparse.Namespace) -> None:
    """Build every pinned worker and declare it in the stack. Each build goes
    into the contract (`workers/<container>/`), which the groups receive."""
    import yaml

    directory = args.contract_dir
    execution = json.loads((directory / "execution.json").read_text())
    commits = execution.get("commits") or {}
    if not commits:
        return
    stack = load_yaml((directory / "stack.yaml").read_text())
    folders = {}
    for name, built in build_workers(commits, args.cache_dir.resolve()).items():
        folders[name] = (directory / "workers" / name).resolve()
        shutil.rmtree(folders[name], ignore_errors=True)
        shutil.copytree(built, folders[name])
    declare_commits(stack["containers"], commits, folders)
    (directory / "stack.yaml").write_text(yaml.safe_dump(stack, sort_keys=False))
    write_json(directory / "execution.json", execution)


def command_runner(args: argparse.Namespace) -> None:
    """Resolve the stack's runner the way Compose will, pin it, fetch it."""
    import yaml

    directory, work = args.contract_dir, args.work_dir
    execution = json.loads((directory / "execution.json").read_text())
    binary = built_runner(directory)
    if binary is not None:
        pin = next(pin for pin in execution["commits"].values() if pin["worker"] == RUNNER)
        return report_runner(directory, execution, binary, pin["commit"])
    stack = load_yaml((directory / "stack.yaml").read_text())
    iii = install_cli(execution["cli"], work)
    name, container = runner_declaration(stack)
    compose = work / "worker-compose.yaml"
    compose.write_text(yaml.safe_dump({"containers": {name: {
        "worker": container["worker"], **({"version": container["version"]} if "version" in container else {}),
    }}}, sort_keys=False))
    subprocess.run(
        [str(iii), "compose", "build", "-f", str(compose)],
        env={**os.environ, "III_COMPOSE_STATE_DIR": str(work / "state"), "NO_COLOR": "1"},
        check=True, stdout=sys.stderr,
    )
    lock = load_yaml((work / "worker-compose.lock").read_text())
    version = lock["containers"][name]["resolved"]["version"]
    # The assembly then resolves this exact release, whatever `latest` means
    # by the time it runs.
    stack.setdefault("containers", {})[name] = {**container, "version": version}
    (directory / "stack.yaml").write_text(yaml.safe_dump(stack, sort_keys=False))
    report_runner(directory, execution, fetch_runner(lock, work), version)


def report_runner(directory: Path, execution: dict[str, Any], binary: Path, version: str) -> None:
    """Record the runner's identity and print its path."""
    catalog = subprocess.run([str(binary), "catalog"], capture_output=True, text=True, check=True).stdout
    identity = {"name": RUNNER, "version": version, **(json.loads(catalog).get("runner") or {})}
    write_json(directory / "runner.json", identity)
    # What the reports name as the runner: the commit it was built from.
    execution["runner_revision"] = identity.get("revision") or version
    write_json(directory / "execution.json", execution)
    print(binary)


def command_contracts(args: argparse.Namespace) -> None:
    directory = args.contract_dir
    execution = json.loads((directory / "execution.json").read_text())
    snapshot = json.loads((directory / "suite.json").read_text())
    stack = load_yaml((directory / "stack.yaml").read_text())
    cli, template = execution["cli"], execution.get("template")
    # A campaign the slots left without a group runs nothing.
    campaigns = [campaign for campaign in snapshot["campaigns"] if campaign.get("groups")]

    include = []
    for campaign in campaigns:
        contract = build_contract(
            campaign,
            execution_key=args.execution_key,
            snapshot=snapshot,
            execution=execution,
            cli=cli,
            compose=compose_of(stack),
            oidc_audience=args.oidc_audience,
            template=template,
            commits=execution.get("commits"),
            kits=stack_kits(stack),
            withheld=stack_withheld(stack),
        )
        write_json(directory / "contracts" / f"{campaign['campaign_id']}.json", contract)
        for group in contract["suite"]["groups"]:
            include.append(
                {
                    "campaign_id": campaign["campaign_id"],
                    "group_id": group["id"],
                    "execution_kind": group["execution_kind"],
                    "runs_on": ["ubuntu-latest"],
                    **({"template_revision": template["revision"]} if template else {}),
                }
            )
    # The fixture heads the groups check out (scripts/executor.sh) and the
    # reports name: only those of a fixture some group uses. Verification
    # checks out its own pin there, never the head.
    groups = [entry["group_id"] for entry in include if entry["group_id"] != "case-registry-verification"]
    used = {name for name in FIXTURES if any(group.startswith(FIXTURES[name][2]) for group in groups)}
    fixtures = {name: revision for name, revision in (execution.get("fixtures") or {}).items() if name in used}
    fallbacks = {name: fallback for name, fallback in (execution.get("fixture_fallbacks") or {}).items()
                 if name in used}
    # The workflow and report_execution.py read this by name.
    image = os.environ.get("HARNESS_E2E_EXECUTOR_IMAGE")
    write_json(
        directory / "contracts" / "resolution.json",
        {
            "matrix": {"include": include},
            "cli_version": cli["version"],
            "campaign_ids": [campaign["campaign_id"] for campaign in campaigns],
            **({"template": template} if template else {}),
            # What a worker built from a commit reports is its Cargo version;
            # the reports name it by the commit.
            **({"stack_commits": stack_commits(execution["commits"])} if execution.get("commits") else {}),
            **({"fixture_revisions": fixtures} if fixtures else {}),
            # A head that did not resolve, and what its groups checked out.
            **({"fixture_fallbacks": fallbacks} if fallbacks else {}),
            # The executor image the execution was prepared in, as
            # scripts/run_in_image.sh resolved it.
            **({"executor_image": image} if image else {}),
        },
    )


def command_lock(args: argparse.Namespace) -> None:
    import yaml

    directory = args.contract_dir
    compose_text = (args.assembled / "worker-compose.yaml").read_text()
    compose = load_yaml(compose_text)
    lock_text = (args.assembled / "worker-compose.lock").read_text()
    lock = load_yaml(lock_text)
    paths = contract_paths(directory)
    runtime = json.loads(paths[0].read_text())["runtime"] if paths else {}
    requested = (runtime.get("kits") or {}).get("requested")
    # The browser the runner brings: added with its graph, or held for a
    # runner built from a commit. One the stack declares is neither.
    brought = compose_added(compose_text) | {
        dependency for pin in (runtime.get("commits") or {}).values()
        if pin.get("worker") == RUNNER for dependency in pin.get("dependencies") or []}
    quiet_browser(compose.get("containers") or {}, brought)
    kits = None
    kit_assets = args.assembled / "kit-assets"
    if requested and not kit_assets.is_dir():
        raise ResolutionError("stack kit installation produced no frozen assets")
    if kit_assets.is_dir():
        manifest = json.loads((kit_assets / "manifest.json").read_text())
        kits_lock_text = (kit_assets / "kits.lock").read_text()
        kits = {
            "requested": requested,
            "lock": load_yaml(kits_lock_text),
            "lock_sha256": manifest["lock_sha256"],
            "assets": manifest["files"],
        }
        destination = directory / "kit-assets"
        if destination.exists():
            shutil.rmtree(destination)
        shutil.copytree(kit_assets, destination)
    for path in paths:
        contract = json.loads(path.read_text())
        contract.pop("idempotency_key", None)
        # The assembled stack no longer tells what the stack declared from the
        # test workers the executor added, which only their groups keep.
        declared = {package_identity(contract)(container)
                    for container in ((contract["runtime"].get("compose") or {}).get("containers") or {}).values()}
        contract["runtime"].setdefault("test_workers", sorted(set(TEST_WORKERS) - declared))
        contract["runtime"].update(compose=compose, lock=lock)
        if kits:
            contract["runtime"]["kits"] = kits
        write_json(path, seal(contract))
    resolution = json.loads((directory / "contracts" / "resolution.json").read_text())
    resolution["stack_versions"] = stack_versions(lock)
    if kits:
        resolution["kits"] = kits
    write_json(directory / "contracts" / "resolution.json", resolution)
    # The stack as it ran, and its lock byte for byte, beside the contracts
    # for whoever reads the execution later.
    execution = json.loads((directory / "execution.json").read_text())
    template = execution.get("template")
    head = {"iii": execution["iii"]}
    if template:
        head["template"] = f"{template['id']}@{template['revision']}"
    if kits:
        head["kits"] = kits["requested"]
    (directory / "stack.yaml").write_text(yaml.safe_dump({**head, **compose}, sort_keys=False))
    (directory / "worker-compose.lock").write_text(lock_text)


def command_runner_binary(args: argparse.Namespace) -> None:
    # The lock sits in the contract, beside the runner built from a commit.
    print(built_runner(args.lock.parent) or fetch_runner(load_yaml(args.lock.read_text()), args.work_dir))


#: How iii and the group launcher say why a call failed, a line each: the
#: CLI's `error[CODE]: message`, `iii trigger`'s `Error: ` and what the engine
#: or a worker answered (JSON, or plain text), and the launcher's `[FAIL] `.
III_ERROR = re.compile(r"^(?:error\[(?P<code>[^\]\s]+)\]: |(?P<trigger>Error: )|\[FAIL\] )(?P<message>.*)$", re.MULTILINE)
ANSI_ESCAPE = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")
#: How much of a failure's message is kept: the cause, not a log.
FAILURE_MESSAGE_LIMIT = 300


def iii_error(text: str) -> dict[str, str | None]:
    """The code and message of the last error iii or the launcher printed in
    `text`, the one that ended the step; without one, its last line is the
    message."""
    text = ANSI_ESCAPE.sub("", text)
    matches = list(III_ERROR.finditer(text))
    code = message = None
    if matches:
        match = matches[-1]
        code, message = match["code"], match["message"]
        if match["trigger"]:
            try:
                answered, _ = json.JSONDecoder().raw_decode(text, match.start("message"))
            except ValueError:
                answered = None
            if isinstance(answered, dict):
                code = answered.get("code") if isinstance(answered.get("code"), str) else None
                message = answered.get("message") if isinstance(answered.get("message"), str) else message
    else:
        lines = [line for line in text.splitlines() if line.strip() and not line.startswith("::")]
        message = lines[-1] if lines else None
    if message:
        message = " ".join(message.split())
        if len(message) > FAILURE_MESSAGE_LIMIT:
            message = message[: FAILURE_MESSAGE_LIMIT - 1] + "…"
    return {"code": code or None, "message": message or None}


def failure_record(directory: Path) -> dict[str, Any]:
    """Why preparation failed, from what scripts/run_in_image.sh left in
    `directory`: the step that failed (`failed` names it) is the phase, and
    what it printed gives the cause. When no executor step failed (one of the
    workflow's own did), the phase is `prepare` and nothing more is known."""
    marker = directory / "failed"
    phase = marker.read_text().strip() if marker.is_file() else ""
    log = directory / f"{phase}.log"
    if not phase or not log.is_file():
        return {"phase": phase or "prepare", "code": None, "message": None}
    return {"phase": phase, **iii_error(log.read_text(errors="replace"))}


def command_failure(args: argparse.Namespace) -> None:
    print(json.dumps(failure_record(args.directory)))


def main() -> int:
    os.environ["III_TELEMETRY_ENABLED"] = "false"
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    dispatch = commands.add_parser("dispatch", help="read the DISPATCH_* inputs")
    runtime = commands.add_parser("runtime")
    slots = commands.add_parser("slots", help="cut suite.json down to the slots the dispatch re-runs")
    commits = commands.add_parser("commits")
    commits.add_argument("--cache-dir", type=Path, required=True, help="builds by repository/commit/folder")
    runner = commands.add_parser("runner")
    runner.add_argument("--work-dir", type=Path, required=True)
    contracts = commands.add_parser("contracts")
    contracts.add_argument("--execution-key", required=True, help="the execution id, or the run id without one")
    contracts.add_argument("--oidc-audience", required=True)
    lock = commands.add_parser("lock")
    lock.add_argument("--assembled", type=Path, required=True, help="directory with the assembled worker-compose.{yaml,lock}")
    for command in (dispatch, runtime, slots, commits, runner, contracts, lock):
        command.add_argument("--contract-dir", type=Path, required=True)
    runner_binary = commands.add_parser("runner-binary")
    runner_binary.add_argument("--lock", type=Path, required=True)
    runner_binary.add_argument("--work-dir", type=Path, required=True)
    failure = commands.add_parser("failure", help="why preparation failed, as one JSON line")
    failure.add_argument("--directory", type=Path, required=True, help="where run_in_image.sh kept the steps")
    args = parser.parse_args()
    handlers = {
        "dispatch": command_dispatch, "runtime": command_runtime, "slots": command_slots,
        "commits": command_commits,
        "runner": command_runner,
        "contracts": command_contracts, "lock": command_lock, "runner-binary": command_runner_binary,
        "failure": command_failure,
    }
    try:
        handlers[args.command](args)
    except (ResolutionError, OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
