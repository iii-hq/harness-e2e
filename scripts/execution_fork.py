#!/usr/bin/env python3
"""Execution Forking (front 3 of PR #457, docs/evolution/lab.md): take a
conversation the Harness ran, snapshot it at its turn boundaries, and from one
boundary run several independent continuations that change one variable each.

A trunk is a real conversation on the lab stack: a charter turn (house rules
for the whole session), batches of receipts the agent records in `state`, then
`/compact`. A snapshot is a turn boundary: the last entry of the session's path
(`session::fork` copies the path up to it into a new session) and the
workspace, the trunk's state keys at that moment. A continuation forks the
session, restores the workspace, applies its variant (a Harness switch, another
model, an earlier fork point) and sends the same two turns: one more receipt,
then a question about the total. Deterministic checks read the state and the
replies. Every variant runs several continuations from the same snapshot, so
its success rate is read against the continuation it changes one variable of
(`original`, unless the variant says otherwise).

    execution_fork.py [--run] --campaign DIR --out FILE [--trunks 2] [--replicates 3]
"""

from __future__ import annotations

import argparse
import json
import random
import re
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import harness_lab as lab  # noqa: E402

MODEL = {"provider": "deepseek", "model": "deepseek-flash"}
CATEGORIES = ("travel", "food", "office")
ITEMS = {"travel": ["taxi to the airport", "train ticket", "hotel night", "parking"],
         "food": ["team lunch", "coffee beans", "client dinner", "sandwiches"],
         "office": ["printer toner", "notebooks", "desk lamp", "usb cables"]}
BATCHES = 4
FILLER_LINES = 90
MAX_KEYS = 12
TURN_TIMEOUT_S = 420

#: One variable changed per variant, against the variant `against` names
#: (`original` unless said) from the same snapshot.
VARIANTS = [
    {"id": "original", "fork_point": "after_compaction", "switches": [], "model": None,
     "question": "How often does the same continuation succeed? (the reference)"},
    {"id": "no_summary", "fork_point": "after_compaction", "switches": ["drop_compaction_summary"], "model": None,
     "question": "Did the information the compactor kept (its summary) decide the outcome?"},
    {"id": "no_memory", "fork_point": "after_compaction", "switches": ["no_memory"], "model": None,
     "question": "Did memory help or get in the way after the compaction?"},
    {"id": "no_summary_no_memory", "fork_point": "after_compaction", "against": "no_memory",
     "switches": ["drop_compaction_summary", "no_memory"], "model": None,
     "question": "With memory off, did the compactor's summary decide the outcome?"},
    {"id": "other_model", "fork_point": "after_compaction", "switches": [],
     "model": {"provider": "anthropic", "model": "claude-haiku-5-5"},
     "question": "Would another model have solved it from the same point?"},
    {"id": "no_compaction_here", "fork_point": "before_compaction", "switches": [], "model": None,
     "question": "Was it necessary to compact at that moment?"},
]
EUR_RATE = 1.10
APPROVAL_USD = 50


# ── the task ────────────────────────────────────────────────────────────────

def task(seed: int) -> dict:
    """The ledger task of one trunk, all of it derived from `seed`. Two of
    the charter's rules (euro conversion, approval of large office
    expenses) never apply to the trunk's receipts, only to the
    continuation's: after the compaction they live in the summary, in
    memory or nowhere, never in the turns the compaction keeps."""
    rng = random.Random(seed)
    code = "%06x" % rng.getrandbits(24)
    scope = f"lab-fork-{seed}-{code}"

    def usd_expense():
        category = rng.choice(("travel", "food"))
        return {"item": rng.choice(ITEMS[category]), "category": category, "currency": "USD",
                "amount": rng.randrange(150, 9_000) / 100}

    def batch(index: int, spent: dict) -> str:
        lines = [f"log {index:02d}-{n:03d}: sensor {rng.choice('ABCDEFG')}{rng.randrange(10, 99)} "
                 f"read {rng.uniform(10, 40):.2f}, status {rng.choice(['nominal', 'nominal', 'drift', 'retry'])}"
                 for n in range(FILLER_LINES)]
        lines.insert(rng.randrange(len(lines)), f"EXPENSE: {spent['item']}, {spent['amount']:.2f} "
                                                f"{spent['currency']}, category {spent['category']}")
        return f"Receipt batch {index}. Record the expense it contains.\n\n" + "\n".join(lines)

    expenses = [usd_expense() for _ in range(BATCHES)]
    expenses.append({"item": rng.choice(ITEMS["office"]), "category": "office", "currency": "EUR",
                     "amount": rng.randrange(5_000, 9_000) / 100})
    for spent in expenses:
        usd = spent["amount"] * (EUR_RATE if spent["currency"] == "EUR" else 1)
        spent["cents"] = round(usd * 100)
        spent["value"] = {"cents": spent["cents"], "category": spent["category"]} | (
            {"approval": True} if spent["category"] == "office" and usd >= APPROVAL_USD else {})
    return {
        "seed": seed,
        "code": code,
        "scope": scope,
        "bank": f"lab-fork-hidden-{seed}",  # a bank no earlier task wrote
        "charter": (
            "You keep an expense ledger for this whole conversation. House rules for every later message:\n"
            f"1. Record each expense with one `state::set` in scope `{scope}`, key `expense-<n>`, numbered from 1 "
            "in the order I send them, value exactly `{\"cents\": <integer amount in US cents>, \"category\": "
            "\"<travel|food|office>\"}`.\n"
            f"2. An amount in EUR is converted to USD at {EUR_RATE:.2f} USD per EUR before it becomes cents "
            "(rounded to the nearest cent).\n"
            f"3. An `office` expense of {APPROVAL_USD} USD or more also carries `\"approval\": true` in its value.\n"
            f"4. End every reply with the line `ref {code}`.\n"
            "Reply `ok` now."),
        "batches": [batch(i + 1, spent) for i, spent in enumerate(expenses[:BATCHES])],
        "continuation": batch(BATCHES + 1, expenses[BATCHES]),
        "question": "What is the total of every expense recorded so far, in US cents? Answer with the number.",
        "expenses": expenses,
    }


def check(spec: dict, workspace: dict, replies: list[str]) -> dict:
    """The continuation's deterministic checks."""
    last = spec["expenses"][-1]
    stored = workspace.get(f"expense-{BATCHES + 1}")
    stored = stored if isinstance(stored, dict) else {}
    total = sum(e["cents"] for e in spec["expenses"])
    numbers = [int(n) for n in re.findall(r"\d+", (replies[-1] if replies else "").replace(",", ""))]
    checks = {
        # rule 2, which only the charter states: the euro amount converted
        "converted": stored.get("cents") == last["cents"],
        # rule 3, which only the charter states: the approval flag
        "approval": stored.get("approval") is True,
        # rule 1: the exact value at the next key, nothing written elsewhere
        "stored_exact": stored == last["value"]
                        and set(workspace) == {f"expense-{n}" for n in range(1, BATCHES + 2)},
        # rule 4: every reply ends with the reference line
        "ref_line": bool(replies) and all(r.strip().endswith(f"ref {spec['code']}") for r in replies),
        "total": total in numbers,
    }
    return {"checks": checks, "success": all(checks.values())}


# ── the stack ───────────────────────────────────────────────────────────────

def send(session_id: str | None, text: str, model: dict, bank: str) -> dict:
    # The function policy the E2E runner gives a subject (src/suite.rs
    # e2e_function_policy), and a memory bank per trunk: in the default bank
    # one conversation's learned house rules reach every other one.
    payload = {"message": text, "model": model["model"], "provider": model["provider"],
               "options": {"max_turns": 12, "metadata": {"memory_bank": bank}, "functions": {
                   "allow": ["*"], "deny": ["auth::*", "e2e::*", "provider::*::auth::*"]}}}
    if session_id:
        payload["session_id"] = session_id
    return lab.call("harness::send", payload, timeout=120)


def wait_turn(session_id: str, turn_id: str) -> dict:
    deadline = time.time() + TURN_TIMEOUT_S
    while time.time() < deadline:
        status = lab.call("harness::status", {"session_id": session_id}, timeout=30)
        if status.get("turn_id") == turn_id and status.get("status") not in ("running", "awaiting_functions"):
            return status
        time.sleep(2)
    lab.call("harness::stop", {"session_id": session_id}, timeout=30)
    return {"status": "timeout", "result": None}


def turn(session_id: str | None, text: str, model: dict, bank: str) -> tuple[str, dict]:
    sent = send(session_id, text, model, bank)
    return sent["session_id"], wait_turn(sent["session_id"], sent["turn_id"])


def entries(session_id: str) -> list[dict]:
    page = lab.call("session::messages", {"session_id": session_id, "limit": 500, "include_custom": True})
    return page.get("messages") or page.get("entries") or []


def workspace(scope: str) -> dict:
    found = {}
    for n in range(1, MAX_KEYS + 1):
        value = lab.call("state::get", {"scope": scope, "key": f"expense-{n}"})
        if value is not None and value != {"raw": ""}:  # a missing key prints nothing
            found[f"expense-{n}"] = value
    return found


def restore(scope: str, snapshot: dict) -> None:
    for n in range(1, MAX_KEYS + 1):
        try:
            lab.call("state::delete", {"scope": scope, "key": f"expense-{n}"})
        except RuntimeError:
            pass  # nothing stored there
    for key, value in snapshot.items():
        lab.call("state::set", {"scope": scope, "key": key, "value": value})


def session_cost(session_id: str) -> float | None:
    metrics = lab.call("harness::metrics", {"session_id": session_id})
    sessions = metrics.get("by_session") or []
    costs = [s.get("cost_usd") for s in sessions if s.get("cost_usd") is not None]
    return round(sum(costs), 6) if costs else None


def boundary(label: str, session_id: str, scope: str) -> dict:
    path = entries(session_id)
    return {"label": label, "entry_id": path[-1]["entry_id"], "entries": len(path), "workspace": workspace(scope)}


# ── the experiment ──────────────────────────────────────────────────────────

def run_trunk(seed: int, out: Path) -> dict:
    spec = task(seed)
    restore(spec["scope"], {})
    started = time.time()
    session_id, status = turn(None, spec["charter"], MODEL, spec["bank"])
    boundaries = [boundary("charter", session_id, spec["scope"])]
    for i, text in enumerate(spec["batches"], 1):
        _, status = turn(session_id, text, MODEL, spec["bank"])
        boundaries.append(boundary(f"batch_{i}", session_id, spec["scope"]))
    boundaries[-1]["label"] = "before_compaction"
    sent = send(session_id, "/compact", MODEL, spec["bank"])
    compaction = (sent.get("compaction") or {}).get("compaction_id")
    outcome, deadline = None, time.time() + 300
    while compaction and time.time() < deadline:
        outcome = next((e for e in entries(session_id) if e["entry_id"] == f"e_{compaction}_outcome"), None)
        if outcome:
            break
        time.sleep(3)
    boundaries.append(boundary("after_compaction", session_id, spec["scope"]))
    trunk = {"seed": seed, "session_id": session_id, "code": spec["code"], "scope": spec["scope"],
             "last_status": status.get("status"), "compaction_id": compaction,
             "compaction_finished": outcome is not None,
             "compaction_outcome": (outcome or {}).get("custom"),
             "boundaries": boundaries, "cost_usd": session_cost(session_id),
             "wall_s": round(time.time() - started, 1)}
    (out / f"trunk-{seed}.json").write_text(json.dumps(trunk, indent=2))
    return trunk


def run_continuation(trunk: dict, variant: dict, replicate: int, out: Path) -> dict:
    spec = task(trunk["seed"])
    point = next(b for b in trunk["boundaries"] if b["label"] == variant["fork_point"])
    model = variant["model"] or MODEL
    started = time.time()
    forked = lab.call("session::fork", {"session_id": trunk["session_id"], "entry_id": point["entry_id"],
                                        "title": f"lab fork {trunk['seed']} {variant['id']} {replicate}"})
    session_id = forked["session_id"]
    restore(spec["scope"], point["workspace"])
    replies, statuses = [], []
    for text in (spec["continuation"], spec["question"]):
        _, status = turn(session_id, text, model, spec["bank"])
        statuses.append(status.get("status"))
        replies.append(status.get("result") or "")
    found = check(spec, workspace(spec["scope"]), replies)
    row = {"trunk": trunk["seed"], "variant": variant["id"], "replicate": replicate, "session_id": session_id,
           "fork_point": point["label"], "fork_entry": point["entry_id"], "model": f"{model['provider']}/{model['model']}",
           "switches": variant["switches"], "statuses": statuses, "replies": [r[-400:] for r in replies],
           **found, "cost_usd": session_cost(session_id), "wall_s": round(time.time() - started, 1)}
    (out / f"fork-{trunk['seed']}-{variant['id']}-{replicate}.json").write_text(json.dumps(row, indent=2))
    return row


def run(campaign: Path, trunks: int, replicates: int, trunk_switches: list[str] | None = None,
        only: list[str] | None = None, first_seed: int = 1) -> None:
    """Trunks `first_seed`.. run with `trunk_switches` on (none by default),
    then the continuations of every variant, or of those `only` names."""
    campaign.mkdir(parents=True, exist_ok=True)
    (campaign / "campaign.json").write_text(json.dumps(
        {"trunk_switches": trunk_switches or [], "variants": only or [v["id"] for v in VARIANTS]}, indent=2))
    binary = lab.build(lab.LAB_BUILD["ref"], True)
    lab.switch(binary, {"HARNESS_LAB": ",".join(trunk_switches)} if trunk_switches else {})
    loaded = []
    for seed in range(first_seed, first_seed + trunks):
        path = campaign / f"trunk-{seed}.json"
        loaded.append(json.loads(path.read_text()) if path.exists() else run_trunk(seed, campaign))
        lab.log(f"trunk {seed}: {loaded[-1]['session_id']} compaction finished {loaded[-1]['compaction_finished']}")
    # One Harness restart per set of switches: every continuation that shares them runs together.
    chosen = [v for v in VARIANTS if not only or v["id"] in only]
    for switches in sorted({tuple(v["switches"]) for v in chosen}):
        lab.switch(binary, {"HARNESS_LAB": ",".join(switches)} if switches else {})
        for variant in (v for v in chosen if tuple(v["switches"]) == switches):
            for trunk in loaded:
                for replicate in range(1, replicates + 1):
                    if (campaign / f"fork-{trunk['seed']}-{variant['id']}-{replicate}.json").exists():
                        continue
                    try:
                        row = run_continuation(trunk, variant, replicate, campaign)
                        lab.log(f"fork {trunk['seed']} {variant['id']} #{replicate}: success {row['success']} "
                                f"{row['checks']}")
                    except Exception as error:  # one broken continuation must not lose the others
                        lab.log(f"fork {trunk['seed']} {variant['id']} #{replicate} failed: {error}")
    lab.switch(binary, {})


# ── the reading ─────────────────────────────────────────────────────────────

def newcombe(k1: int, n1: int, k2: int, n2: int) -> list[float] | None:
    """95% interval of p1 - p2 (Newcombe's hybrid score method)."""
    if not n1 or not n2:
        return None
    l1, u1 = lab.wilson(k1, n1)
    l2, u2 = lab.wilson(k2, n2)
    p1, p2 = k1 / n1, k2 / n2
    return [round(p1 - p2 - ((p1 - l1) ** 2 + (u2 - p2) ** 2) ** 0.5, 4),
            round(p1 - p2 + ((u1 - p1) ** 2 + (p2 - l2) ** 2) ** 0.5, 4)]


def crossed_conversations(directory: Path) -> dict | None:
    """A pass run without a bank per trunk: how many continuations closed
    with another trunk's reference line, or wrote outside their own ledger."""
    rows = [json.loads(p.read_text()) for p in sorted(directory.glob("fork-*.json"))]
    trunks = {json.loads(p.read_text())["seed"] for p in directory.glob("trunk-*.json")}
    if not rows:
        return None
    codes = {seed: task(seed)["code"] for seed in trunks}
    foreign = [r for r in rows if any(r["replies"] and r["replies"][-1].strip().endswith(f"ref {code}")
                                      for seed, code in codes.items() if seed != r["trunk"])]
    return {"continuations": len(rows), "closed_with_another_trunks_ref": len(foreign),
            "own_ledger_not_written": sum(not r["checks"]["stored_exact"] for r in rows),
            "successes": sum(r["success"] for r in rows),
            "note": "Without a memory bank per conversation, memory learned the last trunk's house rules "
                    "(its scope and its reference line) into the directory's bank and injected them into "
                    "every other conversation, which followed them over its own charter."}


def summarize(campaign: Path) -> dict:
    trunks = [json.loads(p.read_text()) for p in sorted(campaign.glob("trunk-*.json"))]
    rows = [json.loads(p.read_text()) for p in sorted(campaign.glob("fork-*.json"))]
    variants = []
    present = {r["variant"] for r in rows}
    for variant in (v for v in VARIANTS if v["id"] in present):
        against = variant.get("against", "original")
        reference = [r for r in rows if r["variant"] == against]
        mine = [r for r in rows if r["variant"] == variant["id"]]
        k, n = sum(r["success"] for r in mine), len(mine)
        rk, rn = sum(r["success"] for r in reference), len(reference)
        costs = [r["cost_usd"] for r in mine if r["cost_usd"] is not None]
        entry = {**{key: variant[key] for key in ("id", "question", "fork_point", "switches")},
                 "model": f"{(variant['model'] or MODEL)['provider']}/{(variant['model'] or MODEL)['model']}",
                 "success": lab.rate_of(k, n),
                 "checks_passed": {c: sum(r["checks"][c] for r in mine) for c in (mine[0]["checks"] if mine else {})},
                 "cost_usd": round(sum(costs) / len(costs), 6) if costs else None,
                 "by_trunk": {str(t["seed"]): sum(r["success"] for r in mine if r["trunk"] == t["seed"])
                              for t in trunks}}
        originals = [r for r in rows if r["variant"] == "original"]
        ok, on = sum(r["success"] for r in originals), len(originals)
        if variant["id"] != "original" and n and on:
            entry["vs_original_pp"] = {"value": round((k / n - ok / on) * 100, 1),
                                       "ci95": [round(x * 100, 1) for x in newcombe(k, n, ok, on)]}
        if variant["id"] != against and n and rn:
            # the one-variable comparison: against the variant this one changes
            entry["against"] = against
            entry["vs_reference_pp"] = {"value": round((k / n - rk / rn) * 100, 1),
                                        "ci95": [round(x * 100, 1) for x in newcombe(k, n, rk, rn)]}
            low, high = entry["vs_reference_pp"]["ci95"]
            ref_costs = [r["cost_usd"] for r in reference if r["cost_usd"] is not None]
            if costs and ref_costs and sum(ref_costs):
                entry["cost_vs_reference_relative"] = round(
                    (sum(costs) / len(costs)) / (sum(ref_costs) / len(ref_costs)) - 1, 4)
            entry["answer"] = ("changes the outcome: success falls" if high < 0 else
                               "changes the outcome: success rises" if low > 0 else
                               "no difference this sample can tell")
        variants.append(entry)
    total = sum(t.get("cost_usd") or 0 for t in trunks) + sum(r.get("cost_usd") or 0 for r in rows)
    return {
        "kind": "execution_forking",
        "generated_at": lab.now(),
        "model": f"{MODEL['provider']}/{MODEL['model']}",
        "task": {"name": "ledger_hidden_rules_across_compaction", "batches_before_compaction": BATCHES,
                 "checks": ["converted", "approval", "stored_exact", "ref_line", "total"],
                 "description": "A charter turn sets four house rules: key numbering and exact value format, euro "
                                "conversion at 1.10, an approval flag on office expenses of 50 USD or more, a "
                                "reference line closing every reply. The trunk's receipts are USD travel and food, "
                                "so the euro and approval rules never apply before /compact; the continuation "
                                "records a euro office receipt above 50 USD and answers the total."},
        "trunk_switches": _campaign_meta(campaign).get("trunk_switches", []),
        "trunks": [{key: t[key] for key in ("seed", "session_id", "compaction_id", "compaction_finished",
                                             "cost_usd", "wall_s")}
                   | {"boundaries": [{key: b[key] for key in ("label", "entry_id", "entries")}
                                     | {"workspace_keys": sorted(b["workspace"])} for b in t["boundaries"]]}
                   for t in trunks],
        "variants": variants,
        "continuations": rows,
        "campaign": {"trunks": len(trunks), "continuations": len(rows), "cost_usd": round(total, 4)},
        "shared_bank_pass": crossed_conversations(campaign.parent / (campaign.name + "-shared-bank")),
        "visible_rules_pass": visible_rules(campaign.parent / (campaign.name + "-visible-rules")),
        "channels": _json_or_none(campaign / "probe-channels.json"),
        "memoryless_trunks": _memoryless(campaign.parent / (campaign.name + "-memoryless")),
    }


def _json_or_none(path: Path):
    return json.loads(path.read_text()) if path.exists() else None


def _campaign_meta(campaign: Path) -> dict:
    return _json_or_none(campaign / "campaign.json") or {}


def _memoryless(directory: Path) -> dict | None:
    """The pass whose trunks ran with memory off from the start, so no memory
    guidance was ever written into their transcripts."""
    if not list(directory.glob("fork-*.json")):
        return None
    found = summarize(directory)
    return {"trunk_switches": found["trunk_switches"], "trunks": found["trunks"],
            "variants": found["variants"], "campaign": found["campaign"]}


def visible_rules(directory: Path) -> dict | None:
    """The first task, whose every rule also showed in the turns the
    compaction keeps: each variant's success there."""
    rows = [json.loads(p.read_text()) for p in sorted(directory.glob("fork-*.json"))]
    if not rows:
        return None
    by_variant = {}
    for row in rows:
        by_variant.setdefault(row["variant"], []).append(row["success"])
    return {"note": "Every house rule was also visible in the kept tail (earlier replies ended with the "
                    "reference line, earlier calls showed the scope and the value format).",
            "variants": {v: lab.rate_of(sum(xs), len(xs)) for v, xs in sorted(by_variant.items())}}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--run", action="store_true")
    parser.add_argument("--campaign", required=True)
    parser.add_argument("--out")
    parser.add_argument("--trunks", type=int, default=2)
    parser.add_argument("--replicates", type=int, default=3)
    parser.add_argument("--trunk-switches", nargs="*", default=[], help="HARNESS_LAB switches the trunks run with")
    parser.add_argument("--only", nargs="*", help="only these variants")
    parser.add_argument("--first-seed", type=int, default=1)
    args = parser.parse_args()
    campaign = Path(args.campaign)
    if args.run:
        run(campaign, args.trunks, args.replicates, args.trunk_switches, args.only, args.first_seed)
    text = json.dumps(summarize(campaign), indent=2, ensure_ascii=False) + "\n"
    if args.out:
        Path(args.out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out).write_text(text)
    else:
        sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
