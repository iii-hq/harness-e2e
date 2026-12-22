#!/usr/bin/env python3
"""Runs a round, one trial of each arm, then grades each trial from its snapshot.

`lk_block.py --execution <id> --block <n> --level <id> --order-seed <int> --max-trials <k> --max-trial-hours <h>
--model <family>=<M> --effort <E>` draws on the subscriptions and needs the owner's go. The caps are the
execution's: `<execution>/cap.json` holds every trial started, across invocations.
"""
import argparse
import importlib
import itertools
import json
import os
import random
import signal
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import lk_arms  # noqa: E402
import lk_break  # noqa: E402
import lk_grade  # noqa: E402
import lk_private  # noqa: E402
import lk_run  # noqa: E402
import lk_stack  # noqa: E402


def arm_order(arms, seed, block):
    """The families take turns; the one seeded order of the arms starts one place later in each block."""
    drawn, rounds = random.Random(seed).sample(("cli", "iii", "kit"), 3), []
    for family in ("claude", "codex"):
        own = [f"{family}-{kind}" for kind in drawn if f"{family}-{kind}" in arms]
        first = block % len(own) if own else 0
        rounds.append(own[first:] + own[:first])
    return [arm for pair in itertools.zip_longest(*rounds) for arm in pair if arm]


def caps(execution, args):
    """The execution's `cap.json`, which the first block writes and no later one changes."""
    file = execution / "cap.json"
    mine = {"max_trials": args.max_trials, "max_trial_hours": args.max_trial_hours, "order_seed": args.order_seed}
    cap = json.loads(file.read_text()) if file.exists() else {**mine, "trials": []}
    if {key: cap[key] for key in mine} != mine:
        raise RuntimeError(f"{file} has other caps or another order seed: {cap}")
    if any(row["block"] == args.block and row["level"] != args.level for row in cap["trials"]):
        raise RuntimeError(f"block {args.block} holds another level")
    return cap


def count(execution, cap, args, arm):
    """Counts a trial before it starts, and refuses one that would pass a cap."""
    hours = sum(row["limit_min"] for row in cap["trials"]) + args.limit_min
    if len(cap["trials"]) >= cap["max_trials"] or hours > cap["max_trial_hours"] * 60:
        raise RuntimeError(f"{arm} would pass the execution's cap of {cap['max_trials']} trials and "
                           f"{cap['max_trial_hours']} trial-hours")
    cap["trials"].append({"block": args.block, "arm": arm, "level": args.level, "limit_min": args.limit_min})
    save(execution, cap)


def save(execution, cap):
    (execution / "cap.json").write_text(json.dumps(cap, indent=2) + "\n")


def warm(execution, level):
    """Grades the reference once per execution: a broken grader stops the block before it draws on a plan."""
    out = execution / "reference"
    if not (out / "grade.json").exists():
        lk_grade.grade(f"{lk_private.PRIVATE}/reference.tar", "work", str(out), level)
    grade = json.loads((out / "grade.json").read_text())
    print(json.dumps({"reference": grade["stage"], "areas": grade["areas"]}), flush=True)
    if grade["stage"] != "graded":
        raise RuntimeError(f"the reference delivery stopped at {grade['stage']}, see {out}/grade.json")
    if not os.path.isdir(lk_grade.CACHE):
        subprocess.run(["cp", "-c", "-R", f"{out}/run/cache", lk_grade.CACHE], check=True)


def grade_trial(trial, level, void, score):
    """Writes the trial's grades, its class and `grade/summary.json`. The grader sees the snapshot alone."""
    if not void:
        snapshot, grades = trial / "snapshot", {}
        branch = json.loads((snapshot / "trial.json").read_text())["branch"]
        for name, ref in (("work", "work"), ("branch", branch)):
            if ref:
                grades[ref] = lk_grade.grade(str(snapshot), ref, str(trial / "grade" / name), level)
                if score:
                    (trial / "grade" / name / "score.json").write_text(
                        json.dumps(score.score(grades[ref], lk_private.rubric()), indent=2) + "\n")
        means = {ref: sum(grade["areas"].values()) / len(grade["areas"]) for ref, grade in grades.items()}
        best = max(means, key=means.get)  # the folder on a tie
        (trial / "grade/summary.json").write_text(json.dumps(
            {"built": means[best], "delivered": means["work"], "built_ref": best}, indent=2) + "\n")
    lk_break.main([str(trial)])


def play(execution, cap, args, runs):
    """Runs the round until it ends or a trial is refused; the trials that ran, and why it stopped."""
    ran = []
    for run in runs:
        trial = execution / f"{run.arm}-b{args.block}"
        existed = os.path.lexists(trial)
        try:
            count(execution, cap, args, run.arm)
        except RuntimeError as e:
            return ran, str(e)
        try:
            record = lk_run.run(run)
        except Exception as e:  # the trials before it still get their grade
            if existed or not os.path.lexists(trial):  # it never started
                cap["trials"].pop()
                save(execution, cap)
            return ran, f"{run.arm}: {e}"
        ran.append((trial, record["void"]))
        if not record["t0"] or record["void"] == "send":
            return ran, f"{run.arm} did not start its turn: {record['errors']}"
    return ran, None


def parse(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--execution", required=True)
    parser.add_argument("--block", type=int, required=True)
    parser.add_argument("--level", default="L4")
    parser.add_argument("--order-seed", type=int, required=True)
    parser.add_argument("--max-trials", type=int, required=True)
    parser.add_argument("--max-trial-hours", type=float, required=True)
    parser.add_argument("--model", action="append", required=True, metavar="FAMILY=M", help="once per family")
    parser.add_argument("--effort", required=True)
    parser.add_argument("--limit-min", type=int, help="the level's own when left out")
    parser.add_argument("--family", choices=("claude", "codex"))
    parser.add_argument("--arms", type=lambda text: text.split(","), default=list(lk_arms.ARMS))
    args = parser.parse_args(argv)
    args.model = dict(model.split("=", 1) for model in args.model)
    if set(args.arms) - set(lk_arms.ARMS):
        parser.error(f"--arms takes {', '.join(lk_arms.ARMS)}")
    args.arms = [arm for arm in args.arms if arm.startswith(args.family or "")]
    if not args.arms or {arm.split("-")[0] for arm in args.arms} - set(args.model):
        parser.error("the round needs an arm, and a --model for each of its families")
    return args


def main(argv=None):
    args, score = parse(argv), None
    if args.level != "C1":  # its one domain has no split, and the calibration's report reads the language by hand
        try:
            score = importlib.import_module("lk_score")
        except ImportError:
            raise SystemExit(f"level {args.level} needs lk_score.py (plan, Task 9), which is not written: "
                             "no trial started")
    args.limit_min = args.limit_min or lk_private.level(args.level)["limit_min"]
    runs = [lk_run.parse(["--execution", args.execution, "--arm", arm, "--block", str(args.block),
                          "--level", args.level, "--model", args.model[arm.split("-")[0]],
                          "--effort", args.effort, "--limit-min", str(args.limit_min)])
            for arm in arm_order(args.arms, args.order_seed, args.block)]
    execution = Path(os.path.realpath(lk_stack.ROOT), args.execution)
    cap = caps(execution, args)
    lk_stack.refuse_if_other_iii()
    execution.mkdir(parents=True, exist_ok=True)
    warm(execution, args.level)
    ran, stopped = play(execution, cap, args, runs)
    failed = [f"the round stopped: {stopped}"] if stopped else []
    for trial, void in ran:
        try:
            grade_trial(trial, args.level, void, score)
        except Exception as e:  # the other trials still get their grade
            failed.append(f"{trial.name} is not graded: {e}")
    print("\n".join(failed), file=sys.stderr)
    return 1 if failed else 0


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))  # its default action skips the cut
    sys.exit(main())
