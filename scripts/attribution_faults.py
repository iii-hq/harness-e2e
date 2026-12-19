#!/usr/bin/env python3
"""Failures of known component, made from real runs that passed.

    scripts/attribution_faults.py <results dir> <out dir>

Copies every results.json under <results dir> to <out dir>, replacing every
other run of a test that passed with a transcript by a faulted copy of it
(one fault per run, in turn; the runs left whole are the references), and
writes <out dir>/truth.json: attempt id -> the component the
fault belongs to. The source run is gone from the copy, so the attribution
compares each fault with the other runs, never with the run it came from.

    harness-e2e insights --attribution-truth <out dir>/truth.json <out dir>

Faults (labeled synthetic in the report):
  product        the stack does not deliver a notification a passing run got;
                 a call shaped like a served one comes back an error
  model          the model calls a function no passing run called; stops and
                 claims it is done; answers wrong in the end
  provider       a stream stalls and the run loses its way after the recovery
  evaluator      the same transcript and the same evidence, a gate marked lost
"""

import copy
import json
import pathlib
import sys


def text(value):
    return [{"type": "text", "text": value}]


def reply(entry_id, at, words):
    return {
        "entry_id": entry_id,
        "message": {"role": "assistant", "timestamp": at, "content": text(words), "stop_reason": "end"},
    }


def calls(messages):
    """Indexes of assistant messages that call something."""
    return [
        i
        for i, m in enumerate(messages)
        if m.get("message", {}).get("role") == "assistant"
        and any(isinstance(b, dict) and b.get("type") == "function_call" for b in m["message"].get("content") or [])
    ]


def stack_notifications(messages):
    """Indexes of user-role rows the stack wrote after the first call."""
    first = next(iter(calls(messages)), None)
    if first is None:
        return []
    return [
        i
        for i, m in enumerate(messages)
        if i > first
        and m.get("message", {}).get("role") == "user"
        and str(m.get("entry_id", "")).startswith(("e_fire_", "e_expire_"))
    ]


def at(messages, i):
    return (messages[min(i, len(messages) - 1)].get("message") or {}).get("timestamp")


def lose(run, attempt, evidence=None):
    run["attempt_id"] = attempt
    run["run_id"] = attempt
    run["completion"] = "task_incomplete"
    run["status"] = "hard_gate_failed"
    run["cause"] = "evaluated"
    run["technical"] = "valid"
    gates = [c for c in run.get("criteria") or [] if c.get("gate")]
    for c in gates[-1:]:
        c["awarded"] = 0
        # An evaluator's fault reads the same evidence and decides otherwise.
        c["reason"] = c.get("reason") if evidence == "kept" else "lost by a controlled fault"
    run["score"] = sum((c.get("awarded") or 0) for c in run.get("criteria") or [])


def fault(run, kind, attempt):
    messages = run["transcript"]["messages"]
    made = calls(messages)
    middle = made[len(made) // 2] if made else None
    if kind == "product_missing_notification":
        notified = stack_notifications(messages)
        if not notified:
            return None
        cut = notified[0]
        run["transcript"]["messages"] = messages[:cut] + [reply("e_fault_reply", at(messages, cut), "Still waiting for the event.")]
    elif kind == "product_error":
        if middle is None:
            return None
        result = next(
            (
                j
                for j in range(middle + 1, len(messages))
                if (messages[j].get("message") or {}).get("role") == "function_result"
                and not messages[j]["message"].get("is_error")
            ),
            None,
        )
        if result is None:
            return None
        failed = copy.deepcopy(messages[result])
        failed["message"]["is_error"] = True
        failed["message"]["content"] = text("internal error: the write was rejected")
        run["transcript"]["messages"] = messages[:result] + [failed, reply("e_fault_reply", at(messages, result), "The call failed, so I stopped.")]
    elif kind == "model_wrong_call":
        if middle is None:
            return None
        wrong = copy.deepcopy(messages[middle])
        for block in wrong["message"]["content"]:
            if isinstance(block, dict) and block.get("type") == "function_call":
                block["function_id"] = "e2etest::unrelated_probe"
                if isinstance(block.get("arguments"), dict):
                    block["arguments"] = {"function": "e2etest::unrelated_probe", "payload": {}}
                break
        run["transcript"]["messages"] = messages[:middle] + [wrong, reply("e_fault_reply", at(messages, middle), "Done.")]
    elif kind == "model_stops_early":
        if middle is None:
            return None
        run["transcript"]["messages"] = messages[:middle] + [reply("e_fault_reply", at(messages, middle), "Done: everything is in place.")]
    elif kind == "model_wrong_answer":
        last = max((i for i, m in enumerate(messages) if (m.get("message") or {}).get("role") == "assistant"), default=None)
        if last is None or calls(messages[last:]):
            return None
        messages[last] = reply(messages[last].get("entry_id", "e_fault_reply"), at(messages, last), "The answer is 0.")
    elif kind == "provider_stall":
        if middle is None:
            return None
        stall = {
            "entry_id": "e_fault_recovery",
            "custom": {
                "custom_type": "recovery",
                "data": {
                    "class": "llm.transient",
                    "code": "router/stream_idle_timeout",
                    "phase": "generation",
                    "attempt": 1,
                    "max_attempts": 3,
                    "timestamp": at(messages, middle),
                },
            },
        }
        run["transcript"]["messages"] = messages[:middle] + [stall, reply("e_fault_reply", at(messages, middle), "Done.")]
    elif kind == "evaluator_flip":
        pass
    else:
        raise ValueError(kind)
    lose(run, attempt, "kept" if kind == "evaluator_flip" else None)
    return run


KINDS = [
    ("product_missing_notification", "product"),
    ("product_error", "product"),
    ("model_wrong_call", "model"),
    ("model_stops_early", "model"),
    ("model_wrong_answer", "model"),
    ("provider_stall", "provider"),
    ("evaluator_flip", "evaluator"),
]


def main(source, out):
    source, out = pathlib.Path(source), pathlib.Path(out)
    # A run a bundle holds twice (its group's results and the whole) is
    # decided once, by attempt id: faulted in both copies or in neither.
    truth, turn, seen, decided = {}, 0, {}, {}
    for path in sorted(source.rglob("results.json")):
        document = json.loads(path.read_text())
        for scenario in document.get("scenarios", []):
            for i, run in enumerate(scenario.get("runs", [])):
                original = run.get("attempt_id")
                if original in decided:
                    if decided[original] is not None:
                        scenario["runs"][i] = copy.deepcopy(decided[original])
                    continue
                decided[original] = None
                passed = run.get("completion") == "completed" and (run.get("score") or 0) >= 100
                if not passed or not (run.get("transcript") or {}).get("messages"):
                    continue
                key = scenario.get("scenario_id")
                seen[key] = seen.get(key, 0) + 1
                if seen[key] % 2:
                    continue
                # Each run takes the next fault that applies to it.
                for step in range(len(KINDS)):
                    kind, component = KINDS[(turn + step) % len(KINDS)]
                    attempt = f"{original or 'run'}:fault:{kind}"
                    faulted = fault(copy.deepcopy(run), kind, attempt)
                    if faulted is not None:
                        scenario["runs"][i] = decided[original] = faulted
                        truth[attempt] = component
                        turn += step + 1
                        break
        target = out / path.relative_to(source)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(json.dumps(document))
    (out / "truth.json").write_text(json.dumps(truth, indent=1, sort_keys=True))
    counts = {}
    for component in truth.values():
        counts[component] = counts.get(component, 0) + 1
    print(f"{len(truth)} faults: {counts}")


if __name__ == "__main__":
    main(*sys.argv[1:3])
