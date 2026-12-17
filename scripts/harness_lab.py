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
        "completion": round(completed / len(counted), 4) if counted else None,
        "completion_ci": wilson(completed, len(counted)),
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


def detection(entry: dict, bug: list[dict], fixed: list[dict]) -> dict:
    """Did the E2E tell the version with the bug from the fixed one, for the
    right reason? A bug-side run is red for the right reason when one of the
    entry's criteria lost points; with no criteria named, when a criterion
    the fixed side awards in full in most runs lost points (its reason is
    then left to the reader). The fixed side recognises the recovery when
    most of its runs keep those criteria whole."""
    bug_runs = [run for run in bug if run["counted"]]
    fixed_runs = [run for run in fixed if run["counted"]]
    expected = entry.get("criteria") or []
    if not expected and fixed_runs:
        whole = defaultdict(int)
        for run in fixed_runs:
            for criterion, got in run["criteria"].items():
                whole[criterion] += (got["awarded"] or 0) >= got["possible"]
        expected = sorted(c for c, n in whole.items() if n * 2 > len(fixed_runs))
    red = [run for run in bug_runs if criterion_failed(run, expected)]
    other_red = [run for run in bug_runs if run not in red and (not run["completed"] or (run["score"] or 0) < 100)]
    green = [run for run in fixed_runs if not criterion_failed(run, expected)]
    lost = defaultdict(int)
    for run in red:
        for criterion in criterion_failed(run, expected):
            lost[criterion] += 1
    if bug and not bug_runs and fixed_runs:
        outcome = "wrong_reason"  # every run failed outside the subject: environment, provider
    elif not bug_runs or not fixed_runs:
        outcome = "not_run"
    elif len(green) * 2 <= len(fixed_runs):
        outcome = "inconclusive"  # the fixed side is red on the same checks
    elif len(red) * 2 > len(bug_runs):
        outcome = "detected"
    elif len(other_red) * 2 > len(bug_runs):
        outcome = "wrong_reason"
    else:
        outcome = "missed"
    return {
        "outcome": outcome,
        "reason": "named" if entry.get("criteria") else "unnamed",
        "checked_criteria": expected,
        "bug": {**arm_summary(bug), "red_right_reason": len(red), "red_other_reason": len(other_red),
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
        rows.append({key: entry[key] for key in ("id", "fix", "pr", "date", "bug_title", "category", "critical",
                                                  "scenarios", "expected")}
                    | detection(entry, bug, fixed) | ({"error": error} if error and not (bug and fixed) else {}))
    ran = [row for row in rows if row["outcome"] != "not_run"]
    decided = [row for row in ran if row["outcome"] != "inconclusive"]

    def rate(group: list[dict]) -> dict:
        hits = sum(row["outcome"] == "detected" for row in group)
        return {"detected": hits, "of": len(group), "rate": round(hits / len(group), 4) if group else None,
                "ci95": wilson(hits, len(group))}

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
            "critical": rate([row for row in decided if row["critical"]]),
            "non_critical": rate([row for row in decided if not row["critical"]]),
            "outcomes": dict(sorted(_count(row["outcome"] for row in rows).items())),
            "static_reading_agreement": rate_agreement(decided),
            "targets": {"critical": 1.0, "non_critical": 0.95},
            "by_category": {key: rate(group) for key, group in sorted(categories.items())},
        },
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
            found = detection({"criteria": signal.get("criteria") or []}, mutated, reference)
            row |= {"outcome": {"detected": "caught"}.get(found["outcome"], found["outcome"]),
                    "checked_criteria": found["checked_criteria"],
                    "mutated": found["bug"], "reference": found["fixed"]}
        # What else moved: cost, time and the first useful answer, either way.
        rng = random.Random(1)
        row["side_effects"] = {key: shift([r[key] for r in mutated if r["counted"] and r[key] is not None],
                                          [r[key] for r in reference if r["counted"] and r[key] is not None], rng)
                               for key in ("cost_usd", "wall_s", "first_useful_response_ms")} if mutated and reference else {}
        rows.append(row)
    decided = [row for row in rows if row["outcome"] not in ("not_run", "inconclusive")]

    def rate(group: list[dict]) -> dict:
        hits = sum(row["outcome"] == "caught" for row in group)
        return {"caught": hits, "of": len(group), "rate": round(hits / len(group), 4) if group else None,
                "ci95": wilson(hits, len(group))}

    return {
        "kind": "mutations",
        "generated_at": now(),
        "model": catalog["model"],
        "runs_per_arm": catalog["runs"],
        "campaign": campaign_cost(campaign),
        "summary": {
            "mutation_detection_rate": rate(decided),
            "critical": rate([row for row in decided if row["critical"]]),
            "outcomes": dict(sorted(_count(row["outcome"] for row in rows).items())),
            "targets": {"critical": 1.0, "overall": 0.9},
        },
        "entries": rows,
    }


def rate_agreement(rows: list[dict]) -> dict:
    """How often the static reading (covered / blind_spot) matched the run."""
    agree = sum((row["expected"] == "covered") == (row["outcome"] == "detected") for row in rows)
    return {"agree": agree, "of": len(rows)}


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
