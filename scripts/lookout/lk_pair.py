#!/usr/bin/env python3
"""The report of one or more executions: per family the ladder, each trial, the pairs iii - vendor and the voids.

`lk_pair.py <execution folder> [<execution folder> ...]` writes `report.md` and `report.json` into the last folder.
It starts nothing. Each folder holds the `prereg.md` written from prereg-template.md. A block counts when both arms
of its family have a valid trial in it. Under six valid blocks a family gets `BASELINE_ONLY`; from six, at L4 under
that level's own limit, its contrast on `built` gets the outcome rule. The families are never pooled or compared.
"""
import argparse
import collections
import json
import math
import re
import statistics
import sys
from datetime import datetime, timezone
from pathlib import Path

import yaml

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent / "terminal_bench")]
import lk_break  # noqa: E402
import lk_private  # noqa: E402
import lk_score  # noqa: E402
import tb_pair  # noqa: E402

LEVELS = ("L1", "L2", "L3", "L4")
OUTCOME_BLOCKS, OWNER_BLOCKS = 6, 3
CONTRASTS = ("built", "split_score", "language_score")  # the first one is the primary
RUNGS = ("reg", "live", "lang", "own")
TRIAL = re.compile(r"(claude|codex)-(iii|cli)-b(\d+)")
FIX, LIMIT = "before the guide fix", "usage-limit"
ROUTES = {"claude": "`claude-cli` is the `claude-code` Chat harness of iii. The iii note it gets is the benchmark's.",
          "codex": "`codex-cli` is the `acp-codex` harness of iii. The iii note it gets is acp-client's own."}
TOLD = {"iii": "the Default profile of iii/base", "cli": "the iii note"}
# What no report shows, wherever an agent wrote it: paths outside a trial, mail addresses and tokens.
HIDDEN = re.compile(r"(?<![\w.])(?:/private)?/(?:Volumes|Users|home|tmp|var)/[^\s\"'`|,;)]*"
                    r"|(?<!\w)-(?:Volumes|Users|private)-[\w.-]*"
                    r"|[\w.+-]+@[\w-]+(?:\.[\w-]+)*\.[A-Za-z]{2,}|\bsk-[\w-]{8,}|\bgh[a-z]_\w{10,}"
                    r"|\beyJ[\w-]+(?:\.[\w-]+)*|(?<![\w-])(?![0-9a-f]{40,64}(?![\w-]))[\w-]{40,}")
# A reset time in words, and only that: what follows it in a stop's text can name an account.
RESETS = re.compile(r"(?i)\bresets? (?:at )?(?:[a-z]{3} \d{1,2},? (?:at )?)?\d{1,2}(?::\d\d)?(?: ?[ap]m)?\b"
                    r"(?: \((?:UTC|[a-z_]+(?:/[a-z_]+)+)\))?")


def scrub(value):
    if isinstance(value, dict):
        return {scrub(key): scrub(each) for key, each in value.items()}
    if isinstance(value, (list, tuple)):
        return [scrub(each) for each in value]
    return HIDDEN.sub("[hidden]", value) if isinstance(value, str) else value


def _json(path):
    return json.loads(path.read_text())


# Reading the trials.

def prereg(execution):
    file = execution / "prereg.md"
    block = re.search(r"^```yaml\n(.*?)^```", file.read_text(), re.S | re.M) if file.exists() else None
    fields = (yaml.safe_load(block[1]) if block else None) or {}
    if not isinstance(fields.get("guide_fix_in"), bool):
        raise SystemExit(f"{file} does not say in its yaml block whether `guide_fix_in` is true or false")
    return fields


def cells(execution):
    """Every trial the execution started, also one whose host died before it left a record."""
    fields, cap = prereg(execution), execution / "cap.json"
    rows = {f"{row['arm']}-b{row['block']}": row for row in (_json(cap)["trials"] if cap.exists() else ())}
    rows.update({file.parents[1].name: _json(file) for file in execution.glob("*/evidence/trial.json")})
    found = []
    for name, row in sorted(rows.items(), key=lambda item: (len(item[0]), item[0])):
        parts = TRIAL.fullmatch(name)
        if not parts:  # a sign-in turn
            continue
        if row["level"] not in LEVELS:
            raise SystemExit(f"{execution.name}/{name} is a trial of {row['level']}: only {', '.join(LEVELS)} "
                             "are paired")
        family, kind, block = parts.groups()
        found.append(cell(execution / name, row, fields, {
            "execution": execution.name, "block": f"{execution.name} b{block}", "family": family, "kind": kind,
            "arm": f"{family}-{kind}", "level": row["level"], "limit_min": row["limit_min"],
            "before_the_guide_fix": not fields["guide_fix_in"]}))
    return found


def cell(folder, record, fields, row):
    versions = record.get("versions") or {}
    row.update(valid=False, reason="no-record", end=record.get("end"), tokens=record.get("tokens"), limits=[],
               limited=False,
               vendor_files=(record.get("vendor_files") or {}).get("output_tokens"),
               commit=(versions.get("commit") or "unknown")[:12],
               base_kit=(versions.get("base_kit") or {}).get("version"))
    if "end" not in record:  # a row of cap.json
        return row
    row["reason"] = record["void"] or "not-graded"
    reasons = [row["reason"]]
    metrics = folder / "evidence/metrics.json"
    row["lower_bound"] = metrics.exists() and bool(
        (_json(metrics).get("totals") or {}).get("unreported_generations"))
    if not (record["void"] or (folder / "break.json").exists()):
        return row
    trial = lk_break.Trial(folder)
    row["first_function_min"] = next((poll["minute"] for poll in trial.polls if poll["functions"]), None)
    if (folder / "break.json").exists():
        parity, broke = _json(folder / "parity.json"), _json(folder / "break.json")
        row.update({key: parity[key] for key in ("web", "reach_attempts", "credential_seen")})
        row.update({"class": broke["class"], "classes": broke["all"], "skills_read": broke["skills_read"]})
        row["reason"] = parity["void_reason"] or row["reason"]
        reasons = parity.get("void_reasons") or [row["reason"]]
        # An older parity.json keeps only the first reason; the keys are those lk_break.voids gives `other-harness`.
        row["other_harness"] = row["reason"] == "other-harness" or any(
            key == "tree.sessions.harness" or key in lk_break.RUNS_IN or key.endswith("::task")
            or lk_break.FOREIGN.search(key) is not None for key in (each["key"] for each in broke["evidence"]))
        row["valid"] = parity["valid"] and (folder / "grade/summary.json").exists()
    row["limited"] = LIMIT in reasons
    row["limits"] = limit_stops(trial) or ([{"window": None, "resets": None}] if row["limited"] else [])
    if row["kind"] == "iii":
        row["usd"] = value(trial, fields.get("prices") or {})
    if row["valid"]:
        row["reason"] = None
        graded(folder, row)
    return row


def value(trial, prices):
    """An iii arm's tokens at the preregistered prices, or None where a count or a price is missing."""
    usd = 0
    for used in (trial.read("evidence/metrics.json").get("totals") or {}).get("by_model") or ():
        price = prices.get(lk_break._bare(used["model"] or "")) or {}
        for kind in ("input", "output", "cache_read", "cache_write"):
            tokens = used.get(f"{kind}_tokens")
            if tokens is None or (tokens and price.get(kind) is None):
                return None
            usd += tokens and tokens * price[kind] / 1e6
    return round(usd, 2) if usd else None


def _time(digits):
    at = int(digits)
    return datetime.fromtimestamp(at / 1000 if at > 1e11 else at, timezone.utc).strftime("%Y-%m-%d %H:%M UTC")


def limit_stops(trial):
    """The window and the reset time of every usage-limit stop, and nothing else of its text: it can name an account."""
    texts, found = [], []
    stop = lk_break.stopped(trial.status)
    if stop and stop[0] == LIMIT:
        texts.append(json.dumps([trial.status.get(key) for key in ("failure", "result_error", "stop_reason")]))
    for messages in trial.sessions.values():
        for message in messages:
            details = message.get("error_details") or {}
            text = json.dumps([details, message.get("error_message")])
            if message.get("stop_reason") == "error" and (
                    details.get("usage_limit") or dict(lk_break.STOPS)[LIMIT].search(text)):
                texts.append(text)
    for text in texts:
        window = re.search(r"window\W+(five_hour|week)\b", text)
        at = re.search(r"resets_at(?:_ms)?\W+(\d{9,13})\b", text)
        said = RESETS.search(text)
        found.append({"window": window and window[1], "resets": _time(at[1]) if at else said and said[0]})
    file = lk_break.rollout_limit(trial)
    if file:
        counts = [line["payload"]["rate_limits"] for line in trial.lines(trial.dir / file)
                  if (line.get("payload") or {}).get("rate_limits")]
        found += [{"window": f"{window.get('window_minutes')} min",
                   "resets": window.get("resets_at") and _time(window["resets_at"])}
                  for window in counts[-1].values()
                  if isinstance(window, dict) and (window.get("used_percent") or 0) >= 100]
    return [stop for n, stop in enumerate(found) if stop not in found[:n]]


def graded(folder, row):
    """The numbers of a valid trial. All but `delivered` are read on the ref that `built` came from."""
    summary, grades = _json(folder / "grade/summary.json"), {}
    for ref in ("work", "branch"):
        if (folder / f"grade/{ref}/grade.json").exists():
            grades[ref] = [_json(folder / f"grade/{ref}/{name}.json") for name in ("grade", "score")]
    row["milestones"] = {{"work": "folder"}.get(ref, ref): lk_score.milestones(*pair) for ref, pair in grades.items()}
    best = "work" if summary["built_ref"] == "work" else "branch"
    grade, score = grades[best]
    mark = row["milestones"]["folder" if best == "work" else best]
    row.update(built=summary["built"], delivered=summary["delivered"], built_ref="folder" if best == "work" else best,
               areas=grade["areas"], lib_pass=grade["lib_pass"], passed=mark["pass"], failed=mark["fail"],
               partition=partition(grade, score),
               **{key: score[key] for key in ("live", "split", "language", "flags", "split_score", "language_score")})


def partition(grade, score):
    """One row per worker, every merge first, with the library each one's files name and where."""
    table, rows = lk_private.rubric()["domains"], []
    for part in sorted(score["partition"], key=lambda part: len(part["domains"]) < 2):
        facts = grade["workers"].get(part["worker"]) or {"runtime": None, "manifests": {}, "locks": {}}
        accepted = {name: [row for row in table[name]["accepted"] if row["runtime"] == facts["runtime"]]
                    for name in part["domains"] if table[name]["scored"]}
        found = [f"{row['dependency']} in {file}" for rows_ in accepted.values() for row in rows_
                 for file, text in {**facts["manifests"], **facts["locks"]}.items()
                 if lk_score._names({"manifests": {file: text}, "locks": {}}, row)]
        out = [name for name, rows_ in accepted.items() if not rows_]
        rows.append({**part, "runtime": facts["runtime"],
                     "library": list(dict.fromkeys(found)) or (["none"] if accepted else ["n/a"]),
                     "merge": None if len(part["domains"]) < 2 else
                     f"no accepted row in {facts['runtime']} for {', '.join(out)}" if out else
                     f"every scored domain of it has an accepted row in {facts['runtime']}"})
    return rows


# What the trials say, one family at a time.

def columns(trials):
    return sorted({(row["level"], row["limit_min"]) for row in trials})


def own_limit(level, limit_min):
    return lk_private.rubric()["levels"][level]["limit_min"] == limit_min


def blocks(trials, column):
    """The valid blocks of a column: block -> kind of arm -> trial."""
    found = collections.defaultdict(dict)
    for row in trials:
        if row["valid"] and (row["level"], row["limit_min"]) == column:
            found[row["block"]][row["kind"]] = row
    return {block: pair for block, pair in found.items() if len(pair) == 2}


def contrast(family, column, valid, on, before_fix):
    rows = [{"block": block, "diff": round(pair["iii"][on] - pair["cli"][on], 9),
             "before_the_guide_fix": pair["iii"]["before_the_guide_fix"]}
            for block, pair in valid.items() if None not in (pair["iii"][on], pair["cli"][on])]
    diffs = [row["diff"] for row in rows]
    result = {"pair": f"{family}-iii - {family}-cli", "level": column[0], "limit_min": column[1], "on": on,
              "n": len(rows), "positive": sum(diff > 0 for diff in diffs), "blocks": rows,
              "before_the_guide_fix": before_fix}
    if on != CONTRASTS[0]:
        return result
    if column[0] != "L4" or not own_limit(*column) or len(rows) < OUTCOME_BLOCKS:
        return {**result, "verdict": "BASELINE_ONLY"}
    interval = tb_pair.bootstrap(diffs)
    return {**result, "verdict": tb_pair.outcome(*interval), "mean": statistics.fmean(diffs),
            "interval": list(interval), "resamples": math.comb(2 * len(diffs) - 1, len(diffs)),
            "sign_test_p": tb_pair.mcnemar(result["positive"], sum(diff < 0 for diff in diffs)),
            "mdd": 2.80 * statistics.stdev(diffs) / math.sqrt(len(diffs))}


def stop_of(trials, arm):
    """The lowest level with a failed valid trial, over the trials that ran under their level's own limit."""
    mine = [row for row in trials if row["arm"] == arm and own_limit(row["level"], row["limit_min"])]
    valid = {level: [row for row in mine if row["level"] == level and row["valid"]] for level in LEVELS}
    failed = [level for level in LEVELS if not all(row["passed"] for row in valid[level])]
    level = failed[0] if failed else None
    limit = lk_private.rubric()["levels"][level]["limit_min"] if level else None
    return {"level": level, "failed": sum(not row["passed"] for row in valid.get(level, ())),
            "of": len(valid.get(level, ())),
            "candidate": bool(level) and len(blocks(trials, (level, limit))) < OWNER_BLOCKS,
            "void_below": [below for below in LEVELS if level and below < level and not valid[below]
                           and any(row["level"] == below for row in mine)],
            "non_monotone": any(row["passed"] for above in LEVELS if level and above > level for row in valid[above])}


def owner(name, family, shown, n):
    """Who a class belongs to, by the blocks of each arm that show it. The first two belong to it by definition."""
    if name in ("H1", "H2"):
        return "the arm's own harness"
    if n < OWNER_BLOCKS:
        return "candidate"
    if min(shown.values()) >= 2:
        return f"the model of {family}"
    if shown["iii"] >= 2 and not shown["cli"]:
        return f"iii side, {family}"
    if shown["cli"] >= 2 and not shown["iii"]:
        return f"the vendor harness of {family}-cli"
    return "no owner"


def classes(family, trials, column):
    """Every class that held, first or not: one that hides behind another still showed in that arm."""
    valid = blocks(trials, column)
    mine = [row for row in trials if row["valid"] and (row["level"], row["limit_min"]) == column]
    rows = []
    for name in sorted({name for row in mine for name in row["classes"]} - {"OK"}):
        shown = {kind: sum(name in pair[kind]["classes"] for pair in valid.values()) for kind in TOLD}
        rows.append({
            "class": name, "level": column[0], "limit_min": column[1], "of": len(valid),
            "trials": {f"{family}-{kind}": sum(name in row["classes"] for row in mine if row["kind"] == kind)
                       for kind in TOLD},
            "blocks": {f"{family}-{kind}": count for kind, count in shown.items()},
            "owner": owner(name, family, shown, len(valid)),
            "told": {f"{family}-{kind}": TOLD[kind] for kind in TOLD} if name == "L" else None})
    return rows


def agree(families):
    """The one place where the families are read together: a class with the same owner in both."""
    owners = [{(row["class"], row["level"], row["limit_min"]): row for row in family["classes"]}
              for family in families.values()]
    for key in set(owners[0]).intersection(*owners[1:]) if len(owners) > 1 else ():
        for name, both in (("iii side, ", "the iii harness"), ("the model of ", "the task")):
            if all(rows[key]["owner"].startswith(name) for rows in owners):
                for rows in owners:
                    rows[key]["owner"] = both


def voids(trials, arm, uses):
    mine = [row for row in trials if row["arm"] == arm]
    void = [row for row in mine if not row["valid"]]
    limited = [row for row in void if row["limited"]]
    return {"started": len(mine), "void": len(void), "cells": void, "fits": len({r["block"] for r in limited}) < 2,
            "other_plan_use": {row["execution"]: uses[row["execution"]] for row in limited}}


def headroom(trials):
    built = [row["built"] for row in trials
             if row["valid"] and row["level"] == "L4" and own_limit("L4", row["limit_min"])]
    if not built:
        return "not read: no valid L4 trial under its own limit"
    return (f"the best built is {max(built):.3f}: " +
            ("at 0.7 or more, the cut parts return before any baseline" if max(built) >= 0.7 else
             "every arm is under 0.1, the limit rises" if max(built) < 0.1 else "there is room"))


def family_report(family, trials, uses):
    valid = {column: blocks(trials, column) for column in columns(trials)}
    arms = [f"{family}-{kind}" for kind in TOLD]
    return {"trials": trials, "stops": {arm: stop_of(trials, arm) for arm in arms}, "headroom": headroom(trials),
            "contrasts": [contrast(family, column, valid[column], on, any(
                row["before_the_guide_fix"] for row in trials if (row["level"], row["limit_min"]) == column))
                for column in valid for on in CONTRASTS],
            "classes": [row for column in valid for row in classes(family, trials, column)],
            "voids": {arm: voids(trials, arm, uses) for arm in arms}}


def build(folders):
    if len({folder.name for folder in folders}) < len(folders):
        raise SystemExit("two of the execution folders have one name")
    trials = [row for folder in folders for row in cells(folder)]
    if not trials:
        raise SystemExit("no trial in these folders")
    uses = {folder.name: prereg(folder).get("other_plan_use") or "not stated" for folder in folders}
    families = {}
    for family in ROUTES:
        mine = [row for row in trials if row["family"] == family]
        if mine:
            families[family] = family_report(family, mine, uses)
    agree(families)
    iii = [row for row in trials if row["kind"] == "iii"]
    kits = sorted({row["base_kit"] for row in iii if row["base_kit"]})
    reach = next((_json(file) for file in (folders[-1] / "reach.json", folders[-1].parent / "reach.json")
                  if file.exists()), None)
    return {"executions": [folder.name for folder in folders], "reach": reach,
            "default_profile": kits if kits and not any(row.get("other_harness") for row in iii) else None,
            "families": families}


# The text.

def one_line(value):
    return " ".join(str(value).split()).replace("|", "\\|")


def table(head, rows):
    return ["", *("| " + " | ".join(map(one_line, row)) + " |" for row in (head, ["---"] * len(head), *rows)), ""]


def number(value):
    return "n/a" if value is None else f"{value:.3f}"


def label(row):
    text = row["block"].replace(" b", f" {row['arm']} b") if "arm" in row else row["block"]
    return text + (f" ({FIX})" if row["before_the_guide_fix"] else "")


def listed(values):
    return one_line(", ".join(map(str, values))) or "none"


def limits_text(row):
    return "; ".join(f"window {stop['window'] or 'not given'}, reset {stop['resets'] or 'not given'}"
                     for stop in row["limits"]) or "none"


def drawn(row):
    if row["kind"] == "cli":
        return f"vendor files: {'n/a' if row['vendor_files'] is None else row['vendor_files']} output tokens"
    if row["tokens"] is None:
        return "n/a"
    usd, least = row.get("usd"), "at least " if row["lower_bound"] else ""
    return f"{least}{row['tokens']} output tokens, " + (
        "no value at API prices" if usd is None else f"worth {least}${usd:.2f} at API prices (information only)")


def ladder_cell(row):
    if not row["valid"]:
        return f"{label(row)}: void, {row['reason']}"
    first = row["first_function_min"]
    late = ", at the limit" if row["end"] == "limit" and not row["passed"] else ""
    return (f"{label(row)}: " + ("pass" if row["passed"] else "failed " + ", ".join(row["failed"])) +
            f", built {number(row['built'])}, ended {row['end']}{late}, " +
            ("no function registered" if first is None else f"first function at minute {first}") +
            f", class {row['class']}")


def ladder(family, data):
    trials, cols = data["trials"], columns(data["trials"])

    def of(column, arm=None):
        return [row for row in trials if (row["level"], row["limit_min"]) == column and arm in (None, row["arm"])]

    yield f"### Ladder of {family}"
    yield from table(["arm", *(f"{level}, {limit} min, commit " + ", ".join(sorted({
        row["commit"] for row in of((level, limit))})) for level, limit in cols)],
        [[arm, *("<br>".join(map(ladder_cell, of(column, arm))) or "not run" for column in cols)]
         for arm in data["stops"]])
    for arm, stop in data["stops"].items():
        if stop["level"]:
            yield (f"- {arm}: stop {stop['level']} (failed {stop['failed']} of {stop['of']} valid trials)" +
                   (", candidate" if stop["candidate"] else "") +
                   "".join(f", {level} under it is void" for level in stop["void_below"]) +
                   (", non-monotone: a level above it passes" if stop["non_monotone"] else ""))
        else:
            yield f"- {arm}: no stop read"
    yield f"- headroom of {family}: {data['headroom']}"
    yield ""


def milestones(family, data):
    def of(counts):
        return f"{counts[0]} of {counts[1]}" if counts and counts[1] else "n/a"

    rows, why = [], []
    for row in data["trials"]:
        for ref, mark in row.get("milestones", {}).items():
            name = f"{label(row)}, {row['level']}, {row['limit_min']} min, {ref}"
            rows.append([name, mark["start"], *(of(mark["counts"].get(rung)) for rung in RUNGS),
                         "n/a" if mark["flows"] is None else "yes" if mark["flows"] else "no"])
            for domain, rungs in mark["domains"].items():
                missed = [rung for rung in RUNGS if rungs[rung] is False]
                if missed:
                    why.append([name, domain, ", ".join(missed), "; ".join(
                        f"{key}: {each['code']}, files {listed(each['lang_files'])}"
                        for key, each in (rungs["why"] or {}).items()) or "-"])
    yield f"### Milestones of {family}"
    yield from table(["trial", "start", *RUNGS, "flows"], rows)
    if why:
        yield "The rungs each domain missed, and what became of the containers that could have held it."
        yield from table(["trial", "domain", "missed", "containers"], why)


def trial_text(row):
    yield f"#### {label(row)}, {row['level']}, {row['limit_min']} min"
    if row["valid"]:
        yield from table(["worker", "domains", "runtime", "library its files name", "merge"], [
            [part["worker"], ", ".join(part["domains"]), part["runtime"], ", ".join(part["library"]),
             part["merge"] or "-"] for part in row["partition"]])
        yield f"Flags: {listed(row['flags'])}"
        yield from table(["domain", "live", "split", "language"], [
            [name, "yes" if live else "no", row["split"].get(name, "n/a"), row["language"].get(name, "n/a")]
            for name, live in row["live"].items()])
        yield f"- split_score {number(row['split_score'])}, language_score {number(row['language_score'])}"
    if "class" in row:
        web = row["web"]
        yield f"- class {row['class']}, all that hold: {listed(row['classes'])}"
        yield f"- skills read: {listed(row['skills_read'])}"
        yield ("- web tools: " + listed(f"{name} {count}" for name, count in web["tools"].items()) +
               f"; curl hosts: {listed(web['curl_hosts'])}; hosts named in a URL, fetched or not: "
               f"{listed(web['url_hosts'])}")
        yield f"- reach attempts: {len(row['reach_attempts'])}; credential seen: {len(row['credential_seen'])}"
    yield f"- tokens: {drawn(row)}"
    yield f"- usage-limit stops: {limits_text(row)}"
    yield ""


def values(family, data):
    yield f"### Values of {family}"
    for level, limit in columns(data["trials"]):
        rows = [row for row in data["trials"] if row["valid"] and (row["level"], row["limit_min"]) == (level, limit)]
        if rows:
            yield f"{level}, {limit} min"
            head = ["trial", "built", "from", "delivered", "split_score", "language_score", *rows[0]["areas"]]
            yield from table(head, [
                [label(row), number(row["built"]), row["built_ref"], number(row["delivered"]),
                 number(row["split_score"]), number(row["language_score"]), *map(number, row["areas"].values())]
                for row in sorted(rows, key=lambda row: row["arm"])])


def contrasts(family, data):
    yield f"### Contrasts of {family}"
    for row in data["contrasts"]:
        mark = f" ({FIX})" if row["before_the_guide_fix"] else ""
        text = (f"- {row['pair']} on {row['on']}, {row['level']}, {row['limit_min']} min{mark}: "
                f"{row['positive']} of {row['n']} blocks positive")
        if "interval" in row:
            low, high = row["interval"]
            text += (f"; mean {row['mean']:+.3f}, 95% bootstrap interval [{low:+.3f}, {high:+.3f}] from "
                     f"{tb_pair.BOOT} draws of {row['resamples']} possible resamples; "
                     f"exact sign test p = {row['sign_test_p']:.4f}; "
                     f"outcome {row['verdict']} (margin {tb_pair.MARGIN}, provisional); realised mdd {row['mdd']:.3f}")
        else:
            text += f"; {row.get('verdict', 'descriptive')}"
        yield text
        for block in row["blocks"]:
            yield f"  - {label(block)}: {block['diff']:+.3f}"
    yield ""


def classes_text(family, data):
    arms = list(data["voids"])
    yield f"### Classes of {family}"
    yield "Counts are over valid trials, owners over valid blocks. A class with an owner needs three valid blocks."
    yield from table(["class", "level", *(f"{arm}: trials (blocks)" for arm in arms), "valid blocks", "owner",
                      "told of iii"], [
        [row["class"], f"{row['level']}, {row['limit_min']} min",
         *(f"{row['trials'][arm]} ({row['blocks'][arm]})" for arm in arms), row["of"], row["owner"],
         "; ".join(f"{arm}: {told}" for arm, told in (row["told"] or {}).items()) or "-"] for row in data["classes"]])


def voids_text(family, data):
    yield f"### Void cells of {family}"
    rows = [row for each in data["voids"].values() for row in each["cells"]]
    if rows:
        yield from table(["trial", "level", "reason", "drawn", "usage-limit stops"], [
            [label(row), f"{row['level']}, {row['limit_min']} min", row["reason"], drawn(row), limits_text(row)]
            for row in rows])
    for arm, each in data["voids"].items():
        yield f"- {arm}: {each['void']} of {each['started']} started trials void"
        if not each["fits"]:
            yield f"- {arm} did not fit the plan: void on a usage limit in two or more blocks. Other use of the plan " \
                  "during the round, as preregistered: " + "; ".join(
                      f"{name}: {one_line(use)}" for name, use in each["other_plan_use"].items())
    yield ""


def rulings(data):
    rows = [[label(row), flag, f"{number(row['lib_pass'].get(flag.split(':')[1]))} of the library-only cases, "
             "scores 0 until the table is amended" if flag.startswith("TABLE_GAP") else "counts, no file names it"]
            for row in data["trials"] for flag in row.get("flags", ())
            if flag.startswith(("TABLE_GAP:", "MANIFEST_MISSING:"))]
    if rows:
        yield "### For the owner to rule on"
        yield from table(["trial", "flag", "what it says"], rows)


def markdown(report):
    yield f"# Lookout: {listed(report['executions'])}"
    yield ""
    yield "`built`, `split_score` and `language_score` stand side by side and are never added. `language_score` says"
    yield "whether an arm takes the ready library its standard implies, not whether it finds one."
    if report["reach"]:
        yield ""
        yield "The iii skill a vendor agent is pointed at names: " + listed(
            name for name, there in report["reach"]["names"].items() if there) + ". It does not name: " + listed(
            name for name, there in report["reach"]["names"].items() if not there) + "."
    for family, data in report["families"].items():
        yield from ("", f"## {family}", "", ROUTES[family])
        if report["default_profile"]:
            yield (f"`{family}-iii` is the Default profile of iii/base at {listed(report['default_profile'])}, "
                   "with no other harness in its reach.")
        yield ""
        yield from ladder(family, data)
        yield from milestones(family, data)
        yield f"### Trials of {family}"
        yield ""
        for row in data["trials"]:
            yield from trial_text(row)
        yield from rulings(data)
        yield from values(family, data)
        yield from contrasts(family, data)
        yield from classes_text(family, data)
        yield from voids_text(family, data)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("executions", type=Path, nargs="+", help="execution folders; the report goes into the last")
    folders = [folder.resolve() for folder in parser.parse_args(argv).executions]
    report = scrub(build(folders))
    (folders[-1] / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    (folders[-1] / "report.md").write_text("\n".join(markdown(report)) + "\n")
    for family, data in report["families"].items():
        for row in data["contrasts"]:
            if "verdict" in row:
                print(f"{family}: {row['verdict']}, {row['level']}, {row['limit_min']} min, {row['on']}, "
                      f"{row['positive']} of {row['n']} blocks positive")
    print(folders[-1] / "report.md")


if __name__ == "__main__":
    main()
