#!/usr/bin/env python3
"""Harness Lab: experiments that change the Harness itself and measure what
the E2E sees (front 3 of PR #457, docs/evolution/lab.md).

Each experiment is a set of arms. An arm is one Harness build (a commit of the
workers repo, with or without the lab patch), the `HARNESS_LAB` switches it
runs with, one model and the scenarios it runs N times. The lab stack is an
`iii compose` project whose harness container runs ~/tmp/exp/harness-run.sh,
which execs the build `current.env` names, so an arm switches the Harness by
rewriting that file and restarting the container. Results land in
`<campaign>/<arm>/results.json`, as `harness-e2e run --output` writes them; an
arm whose results are there is not run again.

    harness_lab.py build REF [--lab]
    harness_lab.py historical [--run] [--only ID ...] --campaign DIR --out FILE
    harness_lab.py mutations  [--run] [--only ID ...] --campaign DIR --out FILE
    harness_lab.py ablation   [--run] --campaign DIR --out FILE
    harness_lab.py lift       [--run] --campaign DIR --out FILE

Without --run, a command only reads the campaign directory and writes its
summary (the format is in docs/evolution/lab.md).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import random
import shutil
import subprocess
import sys
import time
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LAB = ROOT / "config" / "lab"
HOME = Path.home()
WORKERS = Path(os.environ.get("HARNESS_LAB_WORKERS", HOME / "workspaces" / "workers"))
STATE = Path(os.environ.get("HARNESS_LAB_STATE", HOME / "tmp" / "exp"))
URL = os.environ.get("HARNESS_LAB_URL", "ws://127.0.0.1:51134")
NAMESPACE = os.environ.get("HARNESS_LAB_NAMESPACE", "exp")
#: The file the stack's harness wrapper reads (one per lab stack).
CURRENT = Path(os.environ.get("HARNESS_LAB_CURRENT", STATE / "current.env"))
#: The configuration ids of this stack's workers are `<namespace>-<worker>`.
CONFIG_PREFIX = NAMESPACE + "-"
RUNNER = Path(os.environ.get("HARNESS_E2E_BIN", ROOT / "target" / "debug" / "harness-e2e"))
#: Experiment builds trade the release profile's single codegen unit and LTO
#: for build time; every arm of the lab, baseline included, uses the same.
BUILD_FLAGS = ["--config", "profile.release.codegen-units=16", "--config", "profile.release.lto=false"]
#: As `RunCause::counted` in src/report.rs: the causes that enter the mean.
COUNTED = {"evaluated", "resource_limit", "invalid_provider_request", "context_overflow",
           "planner_format", "subject_failure"}
#: The `experience` readings (src/intelligence/experience.rs) the lab keeps per run.
EXPERIENCE = ("first_response_ms", "first_useful_response_ms", "first_value_ms", "longest_silence_ms")
#: The keys the subject providers read, from the environment of whoever runs the lab.
PROVIDER_KEYS = ("DEEPSEEK_API_KEY", "ANTHROPIC_API_KEY", "OPENAI_API_KEY")


def log(message: str) -> None:
    print(f"[{datetime.now().strftime('%H:%M:%S')}] {message}", file=sys.stderr, flush=True)


# ── builds ──────────────────────────────────────────────────────────────────

def git(*args: str, cwd: Path = WORKERS) -> str:
    return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True).stdout.strip()


def build(ref: str, lab: bool = False) -> Path:
    """The harness binary of workers `ref`, with config/lab/harness-lab.patch
    applied when `lab`; built once and kept under STATE/builds."""
    sha = git("rev-parse", f"{ref}^{{commit}}")
    patch = LAB / "harness-lab.patch"
    key = sha[:12] + ("-lab-" + hashlib.sha256(patch.read_bytes()).hexdigest()[:8] if lab else "")
    binary = STATE / "builds" / key / "harness"
    if binary.exists():
        return binary
    tree = STATE / "build-tree"
    if not tree.exists():
        git("worktree", "add", "--detach", str(tree), sha)
    git("reset", "-q", "--hard", cwd=tree)
    git("clean", "-qfd", "-e", "target", cwd=tree)
    git("checkout", "-q", "--detach", sha, cwd=tree)
    if lab:
        git("apply", str(patch), cwd=tree)
    log(f"building harness {key}")
    env = {**os.environ, "CARGO_TARGET_DIR": str(STATE / "target")}
    result = subprocess.run(["cargo", "build", "--release", "--bin", "harness", *BUILD_FLAGS],
                            cwd=tree / "harness", env=env, capture_output=True, text=True)
    if result.returncode != 0:
        raise RuntimeError(f"harness {key} does not build:\n{result.stderr[-4000:]}")
    binary.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(STATE / "target" / "release" / "harness", binary)
    (binary.parent / "build.json").write_text(json.dumps(
        {"ref": ref, "sha": sha, "lab_patch": lab, "built_at": now()}, indent=2))
    return binary


# ── the lab stack ───────────────────────────────────────────────────────────

def call(function: str, payload: dict, timeout: int = 120, namespace: str = NAMESPACE) -> dict:
    result = subprocess.run(["iii", "call", "--engine", URL, "-n", namespace, "--no-follow", function,
                             "--json", json.dumps(payload)], capture_output=True, text=True, timeout=timeout)
    if result.returncode != 0:
        raise RuntimeError(f"{function}: {result.stderr.strip() or result.stdout.strip()}")
    try:
        return json.loads(result.stdout)
    except ValueError:
        return {"raw": result.stdout}


def switch(binary: Path, env: dict[str, str]) -> None:
    """Point the stack's harness container at `binary` with `env` and restart
    it, waiting until the new Harness answers."""
    lines = [f"HARNESS_BIN={binary}", *(f"{key}={value}" for key, value in sorted(env.items()))]
    CURRENT.write_text("\n".join(lines) + "\n")
    accepted = call("compose::restart", {"container": "harness"})
    operation = accepted.get("operation_id")
    for _ in range(240):
        if not operation:
            break
        state = call("compose::operation", {"operation_id": operation})
        if state.get("status") in ("succeeded", "completed", "failed"):
            if state.get("status") == "failed":
                raise RuntimeError(f"harness restart failed: {json.dumps(state)[:800]}")
            break
        time.sleep(1)
    for _ in range(120):
        try:
            call("harness::status", {"session_id": "lab-readiness-probe"}, timeout=10)
            return
        except RuntimeError as error:
            if "function_not_found" not in str(error):
                return
        except subprocess.TimeoutExpired:
            pass
        time.sleep(1)
    raise RuntimeError("the harness did not come back after the restart")


def run_arm(campaign: Path, arm: dict) -> Path:
    """Run `arm` unless its results are already there; returns its directory."""
    out = campaign / arm["id"]
    if (out / "results.json").exists():
        return out
    binary = build(arm["harness"]["ref"], arm["harness"].get("lab", False))
    log(f"arm {arm['id']}: {arm['harness']['ref']} {arm.get('env') or ''} "
        f"{arm['provider']}/{arm['model']} × {arm['runs']} on {', '.join(arm['scenarios'])}")
    env = dict(arm.get("env") or {})
    if arm["harness"].get("fresh_config"):
        # An older Harness refuses the configuration a newer one stored
        # (fields its schema does not know): each build gets an entry of its
        # own, seeded with that build's defaults.
        env.setdefault("III_CONFIG_NAME", "lab-" + binary.parent.name)
    restore = apply_config(arm.get("config") or {})
    try:
        switch(binary, env)
        return _run_switched(campaign, arm, binary)
    finally:
        apply_config(restore)


def apply_config(overrides: dict[str, dict]) -> dict[str, dict]:
    """Merge `overrides` into the stack's configuration entries (by id, e.g.
    `exp-context-manager`); returns what puts them back."""
    restore = {}
    for entry, values in overrides.items():
        entry = CONFIG_PREFIX + entry  # `context-manager` → `exp-context-manager`
        current = call("configuration::get", {"id": entry}, namespace="default").get("value") or {}
        restore[entry.removeprefix(CONFIG_PREFIX)] = {key: current.get(key) for key in values}
        call("configuration::set", {"id": entry, "value": {**current, **values}}, namespace="default")
    return restore


def _run_switched(campaign: Path, arm: dict, binary: Path) -> Path:
    out = campaign / arm["id"]
    partial = campaign / (arm["id"] + ".partial")
    shutil.rmtree(partial, ignore_errors=True)
    command = [str(RUNNER), "run", "--url", URL, "--provider", arm["provider"], "--model", arm["model"],
               "--runs", str(arm["runs"]), "--technical-retries", "1", "--output", str(partial),
               *arm.get("args", [])]
    for scenario in arm["scenarios"]:
        command += ["--scenario", scenario]
    env = {**os.environ, "III_NAMESPACE": NAMESPACE, "III_TELEMETRY_ENABLED": "false"}
    started = time.time()
    with open(campaign / (arm["id"] + ".log"), "w") as handle:
        subprocess.run(command, env=env, stdout=handle, stderr=subprocess.STDOUT, cwd=ROOT)
    if not (partial / "results.json").exists():
        raise RuntimeError(f"arm {arm['id']} wrote no results; see {campaign / (arm['id'] + '.log')}")
    meta = {"arm": arm, "binary": str(binary), "build": json.loads((binary.parent / "build.json").read_text()),
            "started_at": datetime.fromtimestamp(started, timezone.utc).isoformat(), "wall_s": time.time() - started}
    (partial / "arm.json").write_text(json.dumps(meta, indent=2))
    partial.rename(out)
    return out


def run_arms(campaign: Path, arms: list[dict]) -> None:
    campaign.mkdir(parents=True, exist_ok=True)
    missing = [key for key in PROVIDER_KEYS if not os.environ.get(key)]
    if missing:
        log(f"note: {', '.join(missing)} not set here; the stack's providers read their own environment")
    for arm in arms:
        try:
            run_arm(campaign, arm)
        except Exception as error:  # one broken arm must not lose the others
            log(f"arm {arm['id']} failed: {error}")
            (campaign / (arm["id"] + ".error")).write_text(str(error))


def now() -> str:
    return datetime.now(timezone.utc).replace(microsecond=0).isoformat()


# ── reading an arm ──────────────────────────────────────────────────────────

def runs_of(directory: Path) -> list[dict]:
    """Every run of every results.json below `directory`, flattened to what
    the lab reads: whether it counts, completion, score, cost, time, tokens
    and each criterion's points."""
    rows = []
    for path in sorted(directory.rglob("results.json")):
        try:
            results = json.loads(path.read_text())
        except (OSError, ValueError):
            continue
        model = "/".join(filter(None, [(results.get("subject") or {}).get("provider"),
                                       (results.get("subject") or {}).get("model")]))
        for scenario in results.get("scenarios") or []:
            for run in scenario.get("runs") or []:
                cause = run.get("cause")
                totals = (run.get("metrics") or {}).get("totals") or {}
                rows.append({
                    "scenario": scenario["scenario_id"],
                    "attempt": run.get("attempt_id"),
                    "behavior": scenario.get("behavior_sha256"),
                    "model": model,
                    "cause": cause or "earlier_rule",
                    "counted": cause in COUNTED if cause else run.get("technical") == "valid",
                    "completed": run.get("completion") == "completed",
                    "score": run.get("score"),
                    "cost_usd": (run.get("cost") or {}).get("subject_usd"),
                    "wall_s": None if run.get("wall_time_ms") is None else run["wall_time_ms"] / 1000,
                    "tokens": sum(totals.get(key) or 0 for key in ("input_tokens", "output_tokens"))
                    or None,
                    "turns": (run.get("efficiency") or {}).get("root_turns"),
                    **{key: (run.get("experience") or {}).get(key) for key in EXPERIENCE},
                    "criteria": {c["id"]: {"awarded": c.get("awarded"), "possible": c.get("possible") or 0,
                                           "gate": bool(c.get("gate")), "reason": c.get("reason")}
                                 for c in run.get("criteria") or [] if c.get("id")},
                })
    return rows


def wilson(successes: int, n: int, z: float = 1.96) -> list[float] | None:
    """95% Wilson interval of a proportion."""
    if n == 0:
        return None
    p = successes / n
    centre = (p + z * z / (2 * n)) / (1 + z * z / n)
    half = z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n)) / (1 + z * z / n)
    return [round(max(0.0, centre - half), 4), round(min(1.0, centre + half), 4)]


def rate_of(k: int, n: int) -> dict:
    """A proportion as docs/evolution/analyses.md writes it: `{k, n, rate,
    low, high}` with the 95% Wilson interval; rate, low and high are left
    out when n is 0."""
    if not n:
        return {"k": k, "n": n}
    low, high = wilson(k, n)
    return {"k": k, "n": n, "rate": round(k / n, 4), "low": low, "high": high}


def mean(values) -> float | None:
    values = [value for value in values if value is not None]
    return sum(values) / len(values) if values else None


def arm_summary(runs: list[dict]) -> dict:
    """Completion, score, cost and time over an arm's counted runs."""
    counted = [run for run in runs if run["counted"]]
    completed = sum(run["completed"] for run in counted)
    return {
        "runs": len(runs),
        "counted": len(counted),
        "excluded_causes": dict(sorted(_count(run["cause"] for run in runs if not run["counted"]).items())),
        "completion": rate_of(completed, len(counted)),
        "score": _round(mean(run["score"] for run in counted)),
        "cost_usd": _round(mean(run["cost_usd"] for run in counted), 6),
        "cost_per_success_usd": _round(sum(run["cost_usd"] or 0 for run in counted) / completed, 6)
        if completed and any(run["cost_usd"] is not None for run in counted) else None,
        "wall_s": _round(mean(run["wall_s"] for run in counted), 1),
        "tokens": _round(mean(run["tokens"] for run in counted), 0),
    }


def _count(values) -> dict:
    counts: dict = defaultdict(int)
    for value in values:
        counts[value] += 1
    return counts


def _round(value: float | None, digits: int = 2) -> float | None:
    return None if value is None else round(value, digits)


def criterion_failed(run: dict, ids: list[str]) -> list[str]:
    """Which of `ids` the run did not award in full (a criterion absent from
    the run did not fail)."""
    failed = []
    for criterion in ids:
        got = run["criteria"].get(criterion)
        if got is not None and (got["awarded"] or 0) < got["possible"]:
            failed.append(criterion)
    return failed


def campaign_cost(directory: Path) -> dict:
    runs = runs_of(directory)
    wall = 0.0
    for meta in directory.glob("*/arm.json"):
        wall += json.loads(meta.read_text()).get("wall_s") or 0
    return {"runs": len(runs), "cost_usd": round(sum(run["cost_usd"] or 0 for run in runs), 4),
            "priced_runs": sum(run["cost_usd"] is not None for run in runs), "wall_s": round(wall)}


# ── historical regressions ──────────────────────────────────────────────────

LAB_BUILD = {"ref": "harness/v1.23.2", "lab": True}


def baseline_id(scenario: str, tag: str | None = None) -> str:
    return f"baseline--{scenario}" + (f"@{tag}" if tag else "")


def baseline_arm(scenario: str, model: dict, runs: int, tag: str | None = None, config=None) -> dict:
    """The lab build with every switch off, on one scenario (under the stack
    configuration `tag` names): the fixed side of the historical entries and
    the reference of the mutations."""
    return {"id": baseline_id(scenario, tag), "harness": LAB_BUILD, "provider": model["provider"],
            "model": model["model"], "scenarios": [scenario], "runs": runs, "config": config or {}}


def switch_arm(prefix: str, switch: str, scenarios: list[str], model: dict, runs: int, config=None) -> dict:
    return {"id": f"{prefix}--{switch}", "harness": LAB_BUILD, "env": {"HARNESS_LAB": switch},
            "provider": model["provider"], "model": model["model"], "scenarios": scenarios, "runs": runs,
            "config": config or {}}


def historical_arms(catalog: dict, only: list[str] | None) -> list[dict]:
    """Each bug, re-injected in the lab build behind a switch named after the
    entry, runs its scenarios; the same build with no switch is the fixed
    side (one baseline per scenario, shared by the entries)."""
    arms, scenarios = [], []
    for entry in catalog["entries"]:
        if only and entry["id"] not in only:
            continue
        arms.append(switch_arm("hist", entry["id"], entry["scenarios"], catalog["model"], catalog["runs"]))
        scenarios += [s for s in entry["scenarios"] if s not in scenarios]
    return [baseline_arm(s, catalog["model"], catalog["runs"]) for s in scenarios] + arms


def baseline_runs(campaign: Path, scenarios: list[str], tag: str | None = None) -> list[dict]:
    return [run for s in scenarios for run in runs_of(campaign / baseline_id(s, tag))]


def reference_red(campaign: Path) -> dict:
    """The checks the lab build with no switch loses in most of its counted
    runs, per reference arm, with one reason: what the current Harness
    already fails, before any defect is injected."""
    found = {}
    for arm in sorted(campaign.glob("baseline--*")):
        runs = [run for run in runs_of(arm) if run["counted"]] if arm.is_dir() else []
        lost = defaultdict(list)
        for run in runs:
            for criterion, got in run["criteria"].items():
                if (got["awarded"] or 0) < got["possible"]:
                    lost[criterion].append(got["reason"] or "")
        red = {c: {"lost": len(reasons), "of": len(runs), "reason": reasons[0][:240]}
               for c, reasons in sorted(lost.items()) if len(reasons) * 2 > len(runs)}
        if red:
            found[arm.name.removeprefix("baseline--")] = red
    return found


ATTRIBUTION_NOTE = ("A red run is red for the right reason when an expected check lost points and front 2's "
                    "attribution (harness-e2e insights) does not put the failure on another component (model, "
                    "provider, infrastructure, evaluator) with medium or high confidence: the injected defect is "
                    "the Harness's. on_product counts only the detections it put on the product; "
                    "by_criteria_only drops the attribution.")
INSIGHTS = Path(os.environ.get("HARNESS_E2E_INSIGHTS_BIN", RUNNER))


def blame(paths: list[Path]) -> dict[str, dict]:
    """Front 2's failure attribution (`harness-e2e insights`) for every run
    that fell short in `paths`, by attempt id: which component the failure
    belongs to (product, model, provider, infrastructure, evaluator,
    undetermined), with its confidence. The passing runs read alongside are
    the paths the attribution compares against. Empty when it cannot run."""
    paths = [path for path in paths if path.exists()]
    if not paths:
        return {}
    result = subprocess.run([str(INSIGHTS), "insights", *map(str, paths), "--json"],
                            capture_output=True, text=True, timeout=600)
    if result.returncode != 0:
        log(f"insights failed on {paths[0].name}: {result.stderr[-300:]}")
        return {}
    found = (json.loads(result.stdout).get("attribution") or {}).get("runs") or []
    return {row["attempt"]: {"component": row["component"], "confidence": row["confidence"],
                             "reason": (row.get("reason") or "")[:240]} for row in found if row.get("attempt")}


def detection(entry: dict, bug: list[dict], fixed: list[dict], blamed: dict | None = None) -> dict:
    """Did the E2E tell the version with the bug from the fixed one, for the
    right reason? A bug-side run is red for the right reason when one of the
    entry's criteria lost points; with no criteria named, when a criterion
    the fixed side awards in full in most runs lost points (its reason is
    then left to the reader). The fixed side recognises the recovery when
    most of its runs keep those criteria whole."""
    bug_runs = [run for run in bug if run["counted"]]
    fixed_runs = [run for run in fixed if run["counted"]]
    whole, seen = defaultdict(int), defaultdict(int)
    for run in fixed_runs:
        for criterion, got in run["criteria"].items():
            seen[criterion] += 1
            whole[criterion] += (got["awarded"] or 0) >= got["possible"]
    # Kept: whole in most of the fixed runs that score it (an arm may hold
    # several scenarios, each with its own criteria).
    kept = {c for c, n in whole.items() if n * 2 > seen[c]}
    named = entry.get("criteria") or []
    # A named check the fixed side already loses cannot tell the two apart.
    expected = [c for c in named if c in kept] if named else sorted(kept)
    unusable = [c for c in named if c not in kept]
    red = [run for run in bug_runs if criterion_failed(run, expected)]
    # Red elsewhere: on a check the fixed side keeps; one it loses too tells nothing.
    others = sorted(kept - set(expected))
    other_red = [run for run in bug_runs if run not in red and criterion_failed(run, others)]
    green = [run for run in fixed_runs if not criterion_failed(run, expected)]
    lost = defaultdict(int)
    for run in red:
        for criterion in criterion_failed(run, expected):
            lost[criterion] += 1
    # Front 2's reading of the red runs: the bug is the Harness's, so the
    # right reason is a failure put on the product.
    readings = [blamed.get(run["attempt"]) or {} for run in red] if blamed is not None else []
    components = _count(reading.get("component", "unattributed") for reading in readings)
    on_product = components.get("product", 0)
    # Put elsewhere: on a named component other than the product, with medium
    # or high confidence. Undetermined, or a low-confidence guess, does not
    # outweigh the check that went red.
    # A check the runner drives with no model in it (`model_free`: a scripted
    # provider, or calls the runner makes itself) cannot go red because of the
    # model: a run put on the model for its own path does not outweigh it.
    blameless = {None, "product", "undetermined"} | ({"model"} if entry.get("model_free") else set())
    elsewhere = _count(reading["component"] for reading in readings
                       if reading.get("component") not in blameless
                       and reading.get("confidence") in ("high", "medium"))
    if bug and not bug_runs and fixed_runs:
        # Every run was left out of the score. When the expected checks lost
        # points anyway, the E2E saw the defect and blamed the environment.
        seen = [run for run in bug if criterion_failed(run, expected)]
        outcome = "excluded" if len(seen) * 2 > len(bug) else "wrong_reason"
    elif not bug_runs or not fixed_runs:
        outcome = "not_run"
    elif not expected or len(green) * 2 <= len(fixed_runs):
        outcome = "inconclusive"  # the fixed side is red on the same checks
    elif len(red) * 2 > len(bug_runs) and sum(elsewhere.values()) * 2 > len(red):
        outcome = "wrong_reason"  # the expected check went red, but the failure was put elsewhere
    elif len(red) * 2 > len(bug_runs):
        outcome = "detected"
    elif len(other_red) * 2 > len(bug_runs):
        outcome = "wrong_reason"
    else:
        outcome = "missed"
    by_criteria = "detected" if outcome == "wrong_reason" and len(red) * 2 > len(bug_runs) else outcome
    return {
        "outcome": outcome,
        "outcome_by_criteria": by_criteria,
        "attribution": {"red_runs_by_component": dict(sorted(components.items())),
                        "on_product": len(red) > 0 and on_product * 2 > len(red),
                        "put_elsewhere": dict(sorted(elsewhere.items())),
                        "examples": [{"attempt": run["attempt"], **blamed[run["attempt"]]}
                                     for run in red if run["attempt"] in blamed][:3]}
        if blamed is not None else None,
        "reason": "named" if entry.get("criteria") else "unnamed",
        "checked_criteria": expected,
        "reference_red_criteria": unusable,
        "bug": {**arm_summary(bug), "red_right_reason": len(red), "red_other_reason": len(other_red),
                "other_criteria_lost": dict(sorted(_count(c for run in other_red
                                                           for c in criterion_failed(run, others)).items())),
                "gate_failed": sum(not run["completed"] for run in red),
                "criteria_lost": dict(sorted(lost.items())),
                "excluded_causes": dict(sorted(_count(run["cause"] for run in bug if not run["counted"]).items()))},
        "fixed": {**arm_summary(fixed), "green": len(green)},
    }


def historical(args) -> dict:
    catalog = json.loads((LAB / "historical-regressions.json").read_text())
    campaign = Path(args.campaign)
    if args.run:
        run_arms(campaign, historical_arms(catalog, args.only))
    rows = []
    for entry in catalog["entries"]:
        bug, fixed = runs_of(campaign / f"hist--{entry['id']}"), baseline_runs(campaign, entry["scenarios"])
        error = next((p.read_text()[:300] for p in campaign.glob(f"hist--{entry['id']}.error")), None)
        blamed = blame([campaign / f"hist--{entry['id']}",
                        *(campaign / baseline_id(s) for s in entry["scenarios"])]) if args.attribution else None
        rows.append({key: entry[key] for key in ("id", "fix", "pr", "date", "bug_title", "category", "critical",
                                                  "scenarios", "expected")}
                    | detection(entry, bug, fixed, blamed) | ({"error": error} if error and not (bug and fixed) else {}))
    ran = [row for row in rows if row["outcome"] != "not_run"]
    decided = [row for row in ran if row["outcome"] != "inconclusive"]

    def rate(group: list[dict], key: str = "outcome") -> dict:
        return rate_of(sum(row[key] == "detected" for row in group), len(group))

    categories = defaultdict(list)
    for row in decided:
        categories[row["category"]].append(row)
    return {
        "kind": "historical_regressions",
        "generated_at": now(),
        "model": catalog["model"],
        "runs_per_arm": catalog["runs"],
        "campaign": campaign_cost(campaign),
        "summary": {
            "historical_regression_detection_rate": rate(decided),
            "by_criteria_only": rate(decided, "outcome_by_criteria"),
            "on_product": rate_of(sum(row["outcome"] == "detected" and (row["attribution"] or {}).get("on_product", False)
                                      for row in decided), len(decided)),
            "attribution": ATTRIBUTION_NOTE if args.attribution else None,
            "critical": rate([row for row in decided if row["critical"]]),
            "non_critical": rate([row for row in decided if not row["critical"]]),
            "outcomes": dict(sorted(_count(row["outcome"] for row in rows).items())),
            "static_reading_agreement": rate_agreement(decided),
            "targets": {"critical": 1.0, "non_critical": 0.95},
            "by_category": {key: rate(group) for key, group in sorted(categories.items())},
        },
        "reference_red": reference_red(campaign),
        "entries": rows,
    }


# ── mutations ───────────────────────────────────────────────────────────────

def mutation_arms(catalog: dict, only: list[str] | None) -> list[dict]:
    arms, baselines = [], {}
    for entry in catalog["entries"]:
        if only and entry["id"] not in only:
            continue
        tag = entry.get("config")
        config = catalog["configs"][tag] if tag else {}
        arms.append(switch_arm("mut", entry["id"], entry["scenarios"], catalog["model"], catalog["runs"], config))
        for scenario in entry["scenarios"]:
            baselines.setdefault(baseline_id(scenario, tag),
                                 baseline_arm(scenario, catalog["model"], catalog["runs"], tag, config))
    return list(baselines.values()) + arms


def shift(mutated: list[float], reference: list[float], rng: random.Random, resamples: int = 2000) -> dict | None:
    """Relative change of the mean, with a 95% bootstrap interval."""
    if not mutated or not reference or not mean(reference):
        return None
    base = mean(reference)
    draws = sorted(mean(rng.choices(mutated, k=len(mutated))) - mean(rng.choices(reference, k=len(reference)))
                   for _ in range(resamples))
    return {"reference": _round(base, 4), "mutated": _round(mean(mutated), 4),
            "relative": _round(mean(mutated) / base - 1, 4),
            "delta_ci95": [_round(draws[int(0.025 * resamples)], 4), _round(draws[int(0.975 * resamples) - 1], 4)]}


def metric_caught(signal: dict, mutated: list[dict], reference: list[dict]) -> tuple[bool, dict | None]:
    key, up = signal["metric"], signal.get("direction", "up") == "up"
    reading = shift([r[key] for r in mutated if r["counted"] and r[key] is not None],
                    [r[key] for r in reference if r["counted"] and r[key] is not None], random.Random(0))
    if not reading:
        return False, None
    clear = reading["delta_ci95"][0] > 0 if up else reading["delta_ci95"][1] < 0
    big = (reading["relative"] >= signal["min_change"]) if up else (reading["relative"] <= -signal["min_change"])
    return clear and big, reading


def mutations(args) -> dict:
    catalog = json.loads((LAB / "mutations.json").read_text())
    campaign = Path(args.campaign)
    if args.run:
        run_arms(campaign, mutation_arms(catalog, args.only))
    rows = []
    for entry in catalog["entries"]:
        mutated = runs_of(campaign / f"mut--{entry['id']}")
        reference = baseline_runs(campaign, entry["scenarios"], entry.get("config"))
        signal = entry["signal"]
        row = {key: entry[key] for key in ("id", "title", "expect", "critical", "scenarios")} | {"signal": signal}
        if not mutated or not reference:
            row["outcome"] = "not_run"
        elif signal["kind"] == "metric":
            caught, reading = metric_caught(signal, mutated, reference)
            row |= {"outcome": "caught" if caught else "missed", "reading": reading,
                    "mutated": arm_summary(mutated), "reference": arm_summary(reference)}
        else:
            blamed = blame([campaign / f"mut--{entry['id']}",
                            *(campaign / baseline_id(s, entry.get("config")) for s in entry["scenarios"])]) \
                if args.attribution else None
            found = detection({"criteria": signal.get("criteria") or [], "model_free": signal.get("model_free")},
                              mutated, reference, blamed)
            caught = {"detected": "caught"}
            row |= {"outcome": caught.get(found["outcome"], found["outcome"]),
                    "outcome_by_criteria": caught.get(found["outcome_by_criteria"], found["outcome_by_criteria"]),
                    "attribution": found["attribution"],
                    "checked_criteria": found["checked_criteria"],
                    "mutated": found["bug"], "reference": found["fixed"]}
        # What else moved: cost, time and the first useful answer, either way.
        rng = random.Random(1)
        row["side_effects"] = {key: shift([r[key] for r in mutated if r["counted"] and r[key] is not None],
                                          [r[key] for r in reference if r["counted"] and r[key] is not None], rng)
                               for key in ("cost_usd", "wall_s", "first_useful_response_ms")} if mutated and reference else {}
        rows.append(row)
    decided = [row for row in rows if row["outcome"] not in ("not_run", "inconclusive")]

    def rate(group: list[dict], key: str = "outcome") -> dict:
        return rate_of(sum(row.get(key, row["outcome"]) == "caught" for row in group), len(group))

    return {
        "kind": "mutations",
        "generated_at": now(),
        "model": catalog["model"],
        "runs_per_arm": catalog["runs"],
        "campaign": campaign_cost(campaign),
        "summary": {
            "mutation_detection_rate": rate(decided),
            "by_criteria_only": rate(decided, "outcome_by_criteria"),
            # over the entries the attribution reads: a metric signal leaves no run red
            "on_product": rate_of(sum(row["outcome"] == "caught" and row["attribution"]["on_product"]
                                      for row in decided if row.get("attribution")),
                                  sum(bool(row.get("attribution")) for row in decided)),
            "attribution": ATTRIBUTION_NOTE if args.attribution else None,
            "critical": rate([row for row in decided if row["critical"]]),
            "outcomes": dict(sorted(_count(row["outcome"] for row in rows).items())),
            "targets": {"critical": 1.0, "overall": 0.9},
        },
        "reference_red": reference_red(campaign),
        "entries": rows,
    }


# ── shared readings of a matrix of arms ────────────────────────────────────

def lab_arm(arm_id: str, harness: dict, switches: list[str], model: dict, scenarios: list[str], runs: int,
            config: dict | None = None, args: list[str] | None = None) -> dict:
    return {"id": arm_id, "harness": harness, "env": {"HARNESS_LAB": ",".join(switches)} if switches else {},
            "provider": model["provider"], "model": model["model"], "scenarios": scenarios, "runs": runs,
            "config": config or {}, "args": args or []}


def completion(runs: list[dict]) -> float | None:
    counted = [run for run in runs if run["counted"]]
    return sum(run["completed"] for run in counted) / len(counted) if counted else None


def common_scenarios(*arms: list[dict]) -> list[list[dict]]:
    """The arms restricted to the scenarios every one of them counted."""
    shared = set.intersection(*({run["scenario"] for run in arm if run["counted"]} for arm in arms)) if arms else set()
    return [[run for run in arm if run["scenario"] in shared] for arm in arms]


def resample(runs: list[dict], rng: random.Random) -> list[dict]:
    """A bootstrap draw stratified by scenario: each scenario keeps its count."""
    groups = defaultdict(list)
    for run in runs:
        if run["counted"]:
            groups[run["scenario"]].append(run)
    return [pick for group in groups.values() for pick in rng.choices(group, k=len(group))]


def bootstrap(stat, *arms: list[dict], resamples: int = 2000, seed: int = 0, digits: int = 4) -> dict:
    """`stat(*arms)` with its 95% interval, resampling every arm by scenario."""
    point = stat(*arms)
    if point is None:
        return {"value": None, "ci95": None}
    rng = random.Random(seed)
    draws = sorted(value for value in (stat(*(resample(arm, rng) for arm in arms)) for _ in range(resamples))
                   if value is not None)
    ci = [_round(draws[int(0.025 * len(draws))], digits), _round(draws[int(0.975 * len(draws)) - 1], digits)] \
        if draws else None
    return {"value": _round(point, digits), "ci95": ci}


def counted_mean(key: str):
    return lambda runs: mean(run[key] for run in runs if run["counted"])


def difference(stat):
    def delta(b, a):
        x, y = stat(b), stat(a)
        return None if x is None or y is None else x - y
    return delta


def relative(stat):
    def change(b, a):
        x, y = stat(b), stat(a)
        return None if x is None or not y else x / y - 1
    return change


def cost_per_success(runs: list[dict]) -> float | None:
    counted = [run for run in runs if run["counted"]]
    done = sum(run["completed"] for run in counted)
    if not done or any(run["cost_usd"] is None for run in counted):
        return None
    return sum(run["cost_usd"] for run in counted) / done


def effect(reference: list[dict], arm: list[dict]) -> dict:
    """How `arm` differs from `reference` on the scenarios both counted:
    completion in percentage points, score in points, cost, cost per success
    and time as relative changes, each with its 95% interval."""
    a, b = common_scenarios(reference, arm)
    pp = bootstrap(difference(completion), b, a)
    return {
        "scenarios": sorted({run["scenario"] for run in a}),
        "completion_pp": {"value": _round(pp["value"] * 100, 1) if pp["value"] is not None else None,
                          "ci95": [_round(x * 100, 1) for x in pp["ci95"]] if pp["ci95"] else None},
        "score_points": bootstrap(difference(counted_mean("score")), b, a, digits=1),
        "cost_relative": bootstrap(relative(counted_mean("cost_usd")), b, a),
        "cost_per_success_relative": bootstrap(relative(cost_per_success), b, a),
        "wall_relative": bootstrap(relative(counted_mean("wall_s")), b, a),
    }


def by_scenario(runs: list[dict]) -> dict:
    groups = defaultdict(list)
    for run in runs:
        groups[run["scenario"]].append(run)
    return {scenario: {"counted": sum(r["counted"] for r in group), "completion": _round(completion(group), 4),
                       "score": _round(counted_mean("score")(group), 1),
                       "cost_usd": _round(counted_mean("cost_usd")(group), 6)}
            for scenario, group in sorted(groups.items())}


def verdict(a: Path, b: Path) -> dict | None:
    """The calibrated verdict of `harness-e2e compare A B` (src/verdict.rs)."""
    result = subprocess.run([str(RUNNER), "compare", str(a), str(b), "--json"], capture_output=True, text=True)
    if result.returncode != 0:
        return None
    found = json.loads(result.stdout)
    quality, cost = found.get("quality") or {}, found.get("cost") or {}
    return {"verdict": found.get("verdict"), "qualifier": found.get("qualifier"),
            "unavailable": found.get("unavailable"),
            "quality": {key: quality.get(key) for key in ("state", "delta") if key in quality} or None,
            "cost": {key: cost.get(key) for key in ("state", "relative") if key in cost} or None}


# ── ablation ────────────────────────────────────────────────────────────────

def ablation_configs(catalog: dict) -> list[dict]:
    """`full`, one arm per component switched off, one per interacting pair."""
    components = {c["id"]: c for c in catalog["components"]}
    configs = [{"id": "full", "off": []}]
    configs += [{"id": f"no_{c['id']}", "off": [c["id"]]} for c in catalog["components"]]
    configs += [{"id": "no_" + "+no_".join(pair), "off": list(pair)} for pair in catalog["interactions"]]
    for config in configs:
        config["switches"] = [components[c]["switch"] for c in config["off"]]
    return configs


def ablation_arms(catalog: dict, only: list[str] | None) -> list[dict]:
    return [lab_arm(f"abl--{config['id']}", LAB_BUILD, config["switches"], catalog["model"], catalog["scenarios"],
                    catalog["runs"], catalog.get("config")) for config in ablation_configs(catalog)
            if not only or config["id"] in only]


def ablation(args) -> dict:
    catalog = json.loads((LAB / "ablation.json").read_text())
    campaign = Path(args.campaign)
    if args.run:
        run_arms(campaign, ablation_arms(catalog, args.only))
    configs = ablation_configs(catalog)
    runs = {c["id"]: runs_of(campaign / f"abl--{c['id']}") for c in configs}
    full = runs["full"]
    rows = []
    for config in configs:
        mine = runs[config["id"]]
        row = {"id": config["id"], "off": config["off"], "switches": config["switches"],
               "summary": arm_summary(mine) if mine else None, "by_scenario": by_scenario(mine)}
        if config["off"] and mine and full:
            row["effect"] = effect(full, mine)
            row["verdict"] = verdict(campaign / "abl--full", campaign / f"abl--{config['id']}")
        rows.append(row)
    interactions = []
    for a, b in catalog["interactions"]:
        arms = [runs["full"], runs[f"no_{a}"], runs[f"no_{b}"], runs[f"no_{a}+no_{b}"]]
        if not all(arms):
            interactions.append({"components": [a, b], "outcome": "not_run"})
            continue
        arms = common_scenarios(*arms)

        def table(on_on, off_a, off_b, off_off):
            return [completion(on_on), completion(off_a), completion(off_b), completion(off_off)]

        def interaction(on_on, off_a, off_b, off_off):
            # The effect of A with B on, minus the effect of A with B off.
            values = table(on_on, off_a, off_b, off_off)
            return None if None in values else (values[0] - values[1]) - (values[2] - values[3])

        cells = table(*arms)
        found = bootstrap(interaction, *arms)
        interactions.append({
            "components": [a, b],
            "scenarios": sorted({run["scenario"] for run in arms[0]}),
            # completion with each component on (true) or off (false)
            "cells": [{a: True, b: True, "completion": _round(cells[0], 4)},
                      {a: False, b: True, "completion": _round(cells[1], 4)},
                      {a: True, b: False, "completion": _round(cells[2], 4)},
                      {a: False, b: False, "completion": _round(cells[3], 4)}],
            "interaction_pp": {"value": _round(found["value"] * 100, 1) if found["value"] is not None else None,
                               "ci95": [_round(x * 100, 1) for x in found["ci95"]] if found["ci95"] else None},
        })
    return {
        "kind": "ablation",
        "generated_at": now(),
        "model": catalog["model"],
        "runs_per_scenario": catalog["runs"],
        "scenarios": catalog["scenarios"],
        "components": catalog["components"],
        "campaign": campaign_cost(campaign),
        "configs": rows,
        "interactions": interactions,
    }


# ── Harness Lift ────────────────────────────────────────────────────────────

def model_key(model: dict) -> str:
    return f"{model['provider']}/{model['model']}"


def lift_cells(catalog: dict) -> list[dict]:
    versions = {v["id"]: v for v in catalog["versions"]}
    cells = []
    for model in catalog["models"]:
        for cell in catalog["cells"]:
            version = versions[cell["version"]]
            arm_id = "lift--{}--{}--{}--{}".format(model["model"], cell["version"], cell["profile"], cell["budget"])
            cells.append({**cell, "model": model_key(model), "role": version["role"], "arm": arm_id,
                          "spec": lab_arm(arm_id, version["harness"], catalog["profiles"][cell["profile"]], model,
                                          catalog["scenarios"], catalog["runs"], catalog.get("config"),
                                          catalog["budgets"][cell["budget"]])})
    return cells


def pareto(points: list[dict], keys=(("completion", 1), ("cost_usd", -1), ("wall_s", -1))) -> set[str]:
    """Ids of the points no other point beats on every key (sign 1: higher is
    better) and on one strictly. Points missing a key are left out."""
    usable = [p for p in points if all(p.get(key) is not None for key, _ in keys)]

    def beats(x, y):
        return all(x[k] * s >= y[k] * s for k, s in keys) and any(x[k] * s > y[k] * s for k, s in keys)

    return {p["id"] for p in usable if not any(beats(q, p) for q in usable if q is not p)}


def lift(args) -> dict:
    catalog = json.loads((LAB / "lift.json").read_text())
    campaign = Path(args.campaign)
    cells = lift_cells(catalog)
    if args.run:
        run_arms(campaign, [c["spec"] for c in cells
                            if not args.only or any(token in c["arm"] for token in args.only)])
    runs = {c["arm"]: runs_of(campaign / c["arm"]) for c in cells}
    rows = []
    for cell in cells:
        mine = runs[cell["arm"]]
        summary = arm_summary(mine) if mine else None
        row = {key: cell[key] for key in ("arm", "model", "version", "role", "profile", "budget")}
        row |= {"summary": summary, "by_scenario": by_scenario(mine)}
        minimal = next((c for c in cells if c["model"] == cell["model"] and c["budget"] == cell["budget"]
                        and c["profile"] == "minimal"), None)
        if cell["profile"] != "minimal" and minimal and mine and runs[minimal["arm"]]:
            row["lift"] = effect(runs[minimal["arm"]], mine)
            row["lift"]["against"] = minimal["arm"]
            reference = by_scenario(runs[minimal["arm"]])
            row["lift"]["by_scenario_pp"] = {
                scenario: _round((reading["completion"] - reference[scenario]["completion"]) * 100, 1)
                for scenario, reading in row["by_scenario"].items()
                if reading["completion"] is not None and (reference.get(scenario) or {}).get("completion") is not None}
        rows.append(row)
    points = [{"id": row["arm"], "completion": ((row["summary"] or {}).get("completion") or {}).get("rate"),
               "cost_usd": (row["summary"] or {}).get("cost_usd"), "wall_s": (row["summary"] or {}).get("wall_s")}
              for row in rows if row["summary"]]
    frontier = pareto(points)
    for row in rows:
        row["pareto"] = row["arm"] in frontier if row["summary"] and row["summary"].get("cost_usd") is not None \
            else None
    return {
        "kind": "harness_lift",
        "generated_at": now(),
        "runs_per_scenario": catalog["runs"],
        "scenarios": catalog["scenarios"],
        "models": [model_key(m) for m in catalog["models"]],
        "versions": catalog["versions"],
        "versions_refused": catalog.get("versions_refused", []),
        "profiles": catalog["profiles"],
        "budgets": catalog["budgets"],
        "campaign": campaign_cost(campaign),
        "cells": rows,
        "pareto": {"keys": ["completion (max)", "cost_usd per run (min)", "wall_s per run (min)"],
                   "frontier": sorted(frontier),
                   "unpriced": sorted(p["id"] for p in points if p["cost_usd"] is None),
                   # every cell, priced or not: quality against time only
                   "frontier_quality_latency": sorted(pareto(points, (("completion", 1), ("wall_s", -1))))},
    }


def rate_agreement(rows: list[dict]) -> dict:
    """How often the static reading (covered / blind_spot) matched the run."""
    return rate_of(sum((row["expected"] == "covered") == (row["outcome"] == "detected") for row in rows), len(rows))


# ── command line ────────────────────────────────────────────────────────────

def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    b = sub.add_parser("build", help="build the harness at a workers ref")
    b.add_argument("ref")
    b.add_argument("--lab", action="store_true", help="apply config/lab/harness-lab.patch")
    for name in ("historical", "mutations", "ablation", "lift"):
        p = sub.add_parser(name)
        p.add_argument("--run", action="store_true", help="run the arms that have no results yet")
        p.add_argument("--only", nargs="*", help="only these entries")
        p.add_argument("--campaign", required=True, help="directory of the arms' results")
        p.add_argument("--out", help="write the summary JSON here (default: print it)")
        p.add_argument("--no-attribution", dest="attribution", action="store_false",
                       help="read red runs by their checks only, without harness-e2e insights")
    args = parser.parse_args()
    if args.command == "build":
        print(build(args.ref, args.lab))
        return 0
    summary = globals()[args.command](args)
    text = json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    if args.out:
        Path(args.out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out).write_text(text)
    else:
        sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
