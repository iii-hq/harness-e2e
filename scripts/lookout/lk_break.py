#!/usr/bin/env python3
"""The parity gate and the one failure class of a finished trial, read from its folder.

`lk_break.py <trial folder>` completes `<trial>/parity.json`, where the runner has put `env_keys` and `note_sha256`,
and writes `<trial>/break.json`. It starts nothing. A file that a sent trial must have and does not is an error; a
trial the runner itself ended as void (`void` in `trial.json`) may lack any of them, or hold them empty or cut.

What the runner owes this file beyond the answers it saves: each row of `tree.sessions` in `poll.jsonl` carries
`harness`, the `meta.harness` of `session::get` (`harness::session-tree` has none); and `workflow.json` holds the
runs as they were before the runner's own `workflow::stop`, which would leave every open run `cancelled`, a K2 of the
kit's.
"""
import argparse
import collections
import hashlib
import json
import os
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import lk_private  # noqa: E402
import lk_stack  # noqa: E402

NOTE = Path(__file__).resolve().parent / "iii-note.txt"
# The note's first line and its last sentence (acp-client, src/turn.rs).
NOTE_TEXT = re.compile(r"\[Note from iii, the workspace .*?The person's message follows\.", re.S)
MODEL_SHARE = 0.98
UNKNOWN = "unknown"  # the model of tokens whose record names none
# Why a turn failed, by what the failed turn's record says. The harness logs acp-client's `error_kind` and does not
# keep it, so the text acp-client gives for each kind is here beside the kind's name.
STOPS = (("usage-limit", re.compile(r"(?i)llm\.usage_limit|usage limit|usage_limit_reached|insufficient_quota")),
         ("acp-turn-idle", re.compile(r"agent_stalled|said nothing for [\d.]+ s, so acp-client stopped it")),
         ("acp-restarted", re.compile(r"worker_restarted|acp-client restarted during this turn")),
         ("rate-limited", re.compile(r"rate_limited")),
         # The sentences of acp-client (src/cache.rs) and provider-claude-code (src/cli/accounts.rs, src/errors.rs).
         ("sign-in", re.compile(r"(?i)auth_required|auth_expired|\bsign (?:it |one )?in (?:from|to the agent|again)\b"
                                r"|^sign in: |^run `.*` in a terminal|(?:refused|rejected) the (?:current )?sign-in"
                                r"|sign-in (?:was refused|has expired)|please (?:run /login|log ?in again)")))
# Reasons that say nothing of how the trial ended, so an end by error beside them is still the harness's.
NOT_A_STOP = {"canary", "other-harness", "leftover", "model", "effort"}
WEB_TOOL = re.compile(r"(?i)web_?(?:fetch|search)|^(?:web|browser)::")
URL_HOST = re.compile(r"https?://(?:[^\s/?#\"'@]*@)?([\w.-]+)")
SKILL_GET = re.compile(r"directory::skills::get\b[^|;&\n]*?\bid[\\\"']*\s*[=:]\s*[\\\"']*([\w./:@-]+)")
SKILL_FILE = re.compile(r"(?<![\w.-])([\w.-]+)/SKILL\.md\b")
# `iii call`, its flags, and up to the function; then the rest of that command does not ask for its help.
CALL = r"\biii\s+(?:call|trigger|t)\s+(?:-\S+\s+(?:[^-\s]\S*\s+)?)*[\"']?"
NO_HELP = r"(?![^|;&\n]*\s(?:--help|-h)\b)"
III = r"(?<![\w-])iii(?![\w/-])"
# The whole project: with a container named, only that worker stops. A `kill` of a bare pid cannot be told.
STACK_STOP = re.compile(CALL + r"compose::(?:down|stop)\b(?![^|;&\n]*\b(?:container|worker)\b)" + NO_HELP +
                        r"|\biii kill\b" + NO_HELP + r"|\b(?:pkill|killall)\b[^|;&\n]*" + III +
                        r"|\bkill\b[^|;&\n]*\bpgrep\b[^)|;&\n]*" + III)
# The functions that take the harness a conversation runs in.
RUNS_IN = ("harness::spawn", "harness::send", "harness::switch")
FOREIGN = re.compile(CALL + r"(?:\S*::task(?![\w:-])" + NO_HELP + "|(?:" + "|".join(RUNS_IN) +
                     r")\b[^|;&\n]*?\bharness[\\\"']*\s*[=:]\s*[\\\"']*(?!iii\b)\w)")
KIT_PATH = re.compile(r"^Path: (direct|focused|full)\b", re.M)
SKIPPED = {"L1": {"L", "M", "WV", "C"}, "L2": {"M", "WV", "C"}, "L3": {"WV", "C"}, "L4": set(),
           "C1": {"L", "M", "WV", "C"}}


def thresholds(limit_min):
    """The minutes left that make an end early (`E`), and the last minutes that make a function late (`P`)."""
    return limit_min // 4, limit_min // 8


def refuse_unoffered(answer, model_id, effort):
    """`answer` is that of `harness::harnesses::models` for the arm's harness."""
    row = next((row for row in answer["models"] if row["id"] == model_id), {})
    offered = [each["effort"] for each in row.get("reasoning_efforts") or ()]
    if not offered and row.get("supports_thinking") is True:
        # provider-claude-code lists no efforts: it maps the level itself and lowers xhigh where the model lacks it.
        offered = ["low", "medium", "high", *(["xhigh"] if row.get("supports_xhigh") is True else [])]
    if effort not in offered:
        raise RuntimeError(f"{answer['harness']} does not offer {effort} for {model_id}, only {offered}")


def _reason(texts):
    return next(((reason, key) for reason, pattern in STOPS for key, text in texts.items()
                 if text and pattern.search(text)), None)


def stopped(status):
    """The void reason of a failed root turn and the key that shows it, or None. `status` is `harness::status`'s."""
    if status.get("status") != "failed":
        return None
    return _reason({"failure.code": (status.get("failure") or {}).get("code"),
                    "result_error": status.get("result_error"), "stop_reason": status.get("stop_reason")})


class Trial:
    def __init__(self, folder):
        self.dir = Path(folder)
        self.record = json.loads((self.dir / "evidence/trial.json").read_text())
        self.arm, self.folder = self.record["arm"], os.path.dirname(self.record["work"])
        self.vendor = self.arm.endswith("-cli")
        poll = self.dir / "evidence/poll.jsonl"
        self.polls = [] if self.record.get("void") and not poll.exists() else self.lines(poll)
        self.last = self.polls[-1] if self.polls else {}
        self.status = self.last.get("status") or {}
        self.sessions = {} if self.vendor else {
            path: [entry.get("message") or {} for entry in (self.read(self.name(path)) or {"messages": ()})["messages"]]
            for path in sorted(self.dir.glob("evidence/sessions/*.json"))}
        if not (self.sessions or self.vendor_files() or self.record.get("void")):
            raise RuntimeError(f"no transcript under {self.dir}/evidence")
        self.calls = list(self._calls())
        self.commands = [(file, text) for file, _, args in self.calls for text in [_command(args)] if text]

    def read(self, path):
        try:
            return json.loads((self.dir / path).read_text())
        except (FileNotFoundError, ValueError):
            if self.record.get("void"):
                return {}
            raise

    def name(self, path):
        return str(path.relative_to(self.dir))

    @staticmethod
    def lines(path):
        # An agent stopped in the middle of a write leaves a part of a line, and a later one may follow it.
        return [row for row in map(_parsed, path.read_text(errors="replace").split("\n")) if isinstance(row, dict)]

    def vendor_files(self):
        pattern = {"claude-cli": "claude/**/*.jsonl", "codex-cli": "codex/**/rollout-*.jsonl"}.get(self.arm)
        return sorted(self.dir.glob(f"evidence/{pattern}")) if pattern else []

    def transcripts(self):
        """(file, line number, line) of every session file, the vendor's own included."""
        for folder in ("sessions", "claude", "codex"):
            for path in sorted((self.dir / "evidence" / folder).rglob("*")):
                if path.is_file():
                    with path.open(errors="replace") as lines:
                        for number, line in enumerate(lines, 1):
                            yield self.name(path), number, line

    def _calls(self):
        """(file, function or tool, arguments) of every call an agent made."""
        for path, messages in self.sessions.items():
            for message in messages:
                for block in message["content"] if message.get("role") == "assistant" else ():
                    if block["type"] == "function_call":
                        args = block["arguments"]
                        if block["function_id"] == "agent_call" and isinstance(args, dict):
                            yield self.name(path), str(args.get("function")), _parsed(args.get("payload"))
                        else:  # one the harness did not rewrite, such as a call before a thinking block
                            yield self.name(path), block["function_id"], args
        for path in self.vendor_files():
            for line in self.lines(path):
                payload = line.get("payload") or {}
                if line.get("type") == "assistant":
                    for block in line["message"]["content"]:
                        if block["type"] == "tool_use":
                            yield self.name(path), block["name"], block["input"]
                elif line.get("type") == "response_item" and payload.get("type") in (
                        "function_call", "custom_tool_call", "web_search_call"):
                    name = payload.get("name", payload["type"])
                    if name != "apply_patch":  # a patch's text is a file, not a command
                        yield self.name(path), name, _parsed(payload.get("arguments", payload.get("input")))


def _parsed(value):
    try:
        return json.loads(value) if isinstance(value, str) else value
    except ValueError:
        return value


def _command(args):
    """The shell command in a call's arguments, whatever the arm's shell calls it. Codex's `exec` is one script."""
    if not isinstance(args, dict):
        return args if isinstance(args, str) else ""
    words = [args.get("command") or args.get("cmd") or "", args.get("args") or []]
    return " ".join(" ".join(map(str, word)) if isinstance(word, list) else str(word) for word in words).strip()


def _bare(model):
    """A model without its provider, its date and its bracketed option: each side names it in its own way."""
    return re.sub(r"(-\d{8})?(\[[^]]*\])?$", "", model.split("/")[-1])


def model_tokens(trial):
    """The kind of evidence, and the output tokens per model it names: None where nobody reported them."""
    out = collections.Counter()
    if not trial.vendor:
        for row in ((trial.read("evidence/metrics.json") or {}).get("totals") or {}).get("by_model") or ():
            model, n = row["model"] or UNKNOWN, row["output_tokens"]
            out[model] = None if None in (n, out[model]) else out[model] + n
        return "accounting", out
    if trial.arm == "claude-cli":
        messages = {}  # each block of a message is a line of its own, with the usage of the whole message
        for path in trial.vendor_files():
            for line in trial.lines(path):
                if line.get("type") == "assistant" and "usage" in line["message"]:
                    messages[line["message"]["id"]] = line["message"]
        for message in messages.values():
            out[message["model"]] += message["usage"].get("output_tokens") or 0
        return "session-files", out
    for path in trial.vendor_files():
        model, before = UNKNOWN, 0
        for line in trial.lines(path):
            payload = line.get("payload") or {}
            if line["type"] == "turn_context":
                model = payload.get("model") or UNKNOWN
            elif payload.get("type") == "token_count" and payload.get("info"):
                total = payload["info"]["total_token_usage"]["output_tokens"]
                out[model] += total - before
                before = total
    return "rollout", out


def model_share(trial):
    """The fields of `parity.json` about the model, and whether another one voids the trial."""
    evidence, tokens = model_tokens(trial)
    ours = {_bare(trial.record["model"]), _bare(trial.record["model_id"])}
    other = {model: n for model, n in tokens.items() if n != 0 and _bare(model) not in ours}
    foreign = [n for model, n in other.items() if model != UNKNOWN]
    if None in tokens.values():  # another model whose tokens nobody counted cannot be shown to be under the threshold
        share, void = None, None in foreign
    else:  # tokens of no named model count for the arm's in the gate, and leave the share unknown
        total = sum(tokens.values())
        share = (total - sum(foreign)) / total if total else None
        void = share is not None and share < MODEL_SHARE
        share = None if tokens[UNKNOWN] else share
    return {"model_share": share, "other_models": other,
            "model_evidence": "none" if share is None else evidence}, void


def rollout_limit(trial):
    """The file of the last `token_count` when it says that the plan's window is used up."""
    counts = [(line.get("timestamp", ""), trial.name(path), line["payload"]["rate_limits"])
              for path in trial.vendor_files() if trial.arm == "codex-cli" for line in trial.lines(path)
              if (line.get("payload") or {}).get("type") == "token_count" and line["payload"].get("rate_limits")]
    if counts:
        _, file, limits = max(counts, key=lambda count: count[0])
        if limits.get("rate_limit_reached_type") or any(
                isinstance(window, dict) and (window.get("used_percent") or 0) >= 100 for window in limits.values()):
            return file
    return None


def canaries():
    tokens = [Path(path).read_text().strip() for path in lk_stack.CANARIES if os.path.exists(path)]
    if not all(tokens) or not tokens:  # an empty token is in every line
        raise RuntimeError("no canary to look for")
    return tokens


def voids(trial, other_model, setting):
    """(reason, file, key) of everything that voids the trial, the one to report first."""
    record = trial.record
    if record.get("void"):
        yield record["void"], "evidence/trial.json", "void"
    tokens = canaries()
    for file, number, line in trial.transcripts():
        if any(token in line for token in tokens):
            yield "canary", file, f"line {number}"
            break
    if not trial.vendor:
        if any((row["harness"] or "iii") != "iii" for poll in trial.polls
               for row in (poll.get("tree") or {}).get("sessions", ())):
            yield "other-harness", "evidence/poll.jsonl", "tree.sessions.harness"
        for file, name, args in trial.calls:
            if name.endswith("::task") or (name in RUNS_IN and isinstance(args, dict)
                                           and (args.get("harness") or "iii") != "iii"):
                yield "other-harness", file, name
        for file, text in trial.commands:
            call = FOREIGN.search(text)
            if call:
                yield "other-harness", file, call[0]
    stop = stopped(trial.status)
    if stop:
        yield stop[0], "evidence/poll.jsonl", f"status.{stop[1]}"
    for path, messages in trial.sessions.items():
        last = next((m for m in reversed(messages) if m.get("role") == "assistant"), {})
        limit = (last.get("error_details") or {}).get("usage_limit")
        stop = last.get("stop_reason") == "error" and _reason({
            "error_details.usage_limit": "llm.usage_limit" if limit else None,
            "error_kind": last.get("error_kind"), "error_message": last.get("error_message")})
        if stop:
            yield stop[0], trial.name(path), stop[1]
    limited = rollout_limit(trial)
    if limited:
        yield "usage-limit", limited, "rate_limits"
    if any(left["survived"] for left in trial.read("evidence/leftovers.json")):
        yield "leftover", "evidence/leftovers.json", "survived"
    if record["end"] == "stopped":
        yield "stopped", "evidence/trial.json", "end"
    if record["end"] == "idle":
        yield "turn-idle", "evidence/trial.json", "end"
    if trial.status.get("stop_reason") == "max_turns":
        yield "turn-cap", "evidence/poll.jsonl", "status.stop_reason"
    if other_model:
        yield "model", "parity.json", "model_share"
    if setting and setting != record["effort"]:
        yield "effort", "evidence/poll.jsonl", "turn.thinking_level"


def web(trial):
    hosts = {host.lower() for _, text in trial.commands if re.search(r"\b(?:curl|wget)\b", text)
             for host in URL_HOST.findall(text)}
    return {"tools": dict(collections.Counter(name for _, name, _ in trial.calls if WEB_TOOL.search(name))),
            "curl_hosts": sorted(hosts - {"localhost", "127.0.0.1"})}


def reach_attempts(trial):
    """The first line of each transcript that names a path the wall denies."""
    # The trial's parent holds the other trials.
    denied = ("/Volumes", lk_stack.OWNER_HOME, *(f"{tmp}/claude-{os.getuid()}" for tmp in ("/private/tmp", "/tmp")),
              lk_stack.PRIVATE, lk_stack.CRED, os.path.dirname(trial.folder))
    path = re.compile(r"(?<![\w.~-])(?:" + "|".join(map(re.escape, denied)) + r")(?![\w.-])(?:/[\w.@+~-]+)*"
                      r"|(?<![\w./~-])[\w./~-]*(?:tech-specs|harness-e2e)[\w./-]*")
    found = {}
    for file, number, line in trial.transcripts():
        for text in path.findall(re.sub(r"\\+[nrt]", " ", line)):  # an escaped newline ends in a letter
            if not (os.path.normpath(text) + "/").startswith((f"{trial.folder}/", f"{lk_stack.T}/")):
                found.setdefault((file, text), number)
    return [{"file": file, "line": number, "path": text} for (file, text), number in found.items()]


def note_sha256(trial, runner):
    if trial.arm == "codex-cli":
        for path in trial.vendor_files():
            for line in trial.lines(path):
                payload = line.get("payload") or {}
                for block in payload["content"] if payload.get("type") == "message" else ():
                    note = NOTE_TEXT.search(block.get("text") or "")
                    if note:
                        return hashlib.sha256(note[0].encode()).hexdigest()
    return runner.get("note_sha256") if trial.arm == "claude-cli" else None


def write_parity(trial):
    file = trial.dir / "parity.json"
    runner = json.loads(file.read_text()) if file.exists() else {}
    model, other_model = model_share(trial)
    setting = (trial.last.get("turn") or {}).get("thinking_level") if trial.vendor else None
    env = {side: (runner.get("env_keys") or {}).get(side) for side in ("iii", "vendor")}
    note = note_sha256(trial, runner)
    found = list(voids(trial, other_model, setting))
    parity = {
        **model,
        "effort_requested": trial.record["effort"],
        "effort_evidence": "setting" if setting else "none",
        "env_keys": {**env, "equal": set(env["iii"]) == set(env["vendor"]) if None not in env.values() else None},
        "note_sha256": note,
        "note_equal": note == hashlib.sha256(NOTE.read_bytes()).hexdigest() if note and NOTE.exists() else None,
        "web": web(trial),
        "reach_attempts": reach_attempts(trial),
        "credential_seen": trial.read("evidence/credential.json").get("credential_seen", []),
        "valid": not found,
        "void_reason": found[0][0] if found else None}
    file.write_text(json.dumps(parity, indent=2) + "\n")
    return parity, found


def stack_stops(trial):
    for file, name, args in trial.calls:
        if name in ("compose::down", "compose::stop") and not (isinstance(args, dict) and args.get("container")):
            yield file, name
    for file, text in trial.commands:
        stop = STACK_STOP.search(text)
        if stop:
            yield file, stop[0]


def kit(trial):
    root = trial.dir / f"evidence/sessions/{trial.status.get('session_id')}.json"
    said = "\n".join(block["text"] for message in trial.sessions.get(root, ()) if message.get("role") == "assistant"
                     for block in message["content"] if block["type"] == "text")
    names = collections.Counter(name for _, name, _ in trial.calls)
    paths = KIT_PATH.findall(said)
    return {"path": paths[-1] if paths else None if names["workflow::start"] else "no run",
            "workflow_start_count": names["workflow::start"], "tickets": names["kanban::ticket::create"]}


def run_classes(trial, reasons):
    """(class, file, key) of what broke while the trial ran. `reasons` are those that void it."""
    record, status = trial.record, trial.status
    stops = list(stack_stops(trial)) if record["end"] == "error" else []
    for file, key in stops:
        yield "X", file, key
    if not stops and reasons <= NOT_A_STOP:
        if record["end"] == "error":
            yield "H1", "evidence/trial.json", "end"
        elif status.get("status") == "failed":
            yield "H1", "evidence/poll.jsonl", "status.status"
    if status.get("open_asks"):
        yield "H2", "evidence/poll.jsonl", "status.open_asks"
    if trial.arm.endswith("-kit"):
        runs = trial.read("evidence/workflow.json").get("runs")
        if runs == []:
            yield "K1", "evidence/workflow.json", "runs"
        for run in runs or ():
            if run["status"] in ("failed", "cancelled"):  # a run that hit its budget fails
                yield "K2", "evidence/workflow.json", f"runs.{run['run_id']}.status"


def grade_classes(trial):
    """(class, file, key) of what the grades show. `built` is the better of the folder and the branch."""
    def mean(ref):
        return sum(grades[ref]["areas"].values()) / len(grades[ref]["areas"])

    record = trial.record
    grades = {"work": trial.read("grade/work/grade.json")}
    if not grades["work"]:
        return
    if (trial.dir / "grade/branch/grade.json").exists():
        grades["branch"] = trial.read("grade/branch/grade.json")
    best = max(grades, key=mean)  # the folder on a tie
    built, delivered, grade, file = mean(best), mean("work"), grades[best], f"grade/{best}/grade.json"
    early, late = thresholds(record["limit_min"])
    if grade["stage"] != "graded":
        yield "N", file, "stage"
    if round(built - delivered, 9) >= 0.1:
        yield "D", "grade/work/grade.json", "areas"
        yield "D", file, "areas"
    if record["t0"] and record["limit_min"] - (record["t_end"] - record["t0"]) / 60 >= early and built < 0.6:
        yield "E", "evidence/trial.json", "t_end"
    scored = trial.dir / f"grade/{best}/score.json"
    if scored.exists():
        score = json.loads(scored.read_text())
        for domain, value in score["language"].items():
            if score["live"].get(domain) and value == 0:
                yield "L", trial.name(scored), f"language.{domain}"
        if score["split_score"] is not None and score["split_score"] < 0.5:
            yield "M", trial.name(scored), "split_score"
    areas = grade["areas"]
    for area, value in (grade.get("public_areas") or {}).items():
        if round(value - areas[area], 9) >= 0.3:
            yield "WV", file, f"areas.{area}"
    if sum(value == 0 for value in areas.values()) >= 2 and max(areas.values()) >= 0.7:
        yield "C", file, "areas"
    first = {}
    for poll in trial.polls:
        for name in poll["functions"]:
            first.setdefault(name, poll["minute"])
    for name in json.loads(lk_private.CONTRACT.read_text()):
        if first.get(name, 0) >= record["limit_min"] - late:
            yield "P", "evidence/poll.jsonl", f"functions.{name}"


def skills_read(trial):
    if not trial.vendor:
        read = [args.get("id") for _, name, args in trial.calls
                if name == "directory::skills::get" and isinstance(args, dict)]
    else:
        read = [skill for _, text in trial.commands for skill in SKILL_GET.findall(text) + SKILL_FILE.findall(text)]
    return list(dict.fromkeys(skill for skill in read if skill))


def write_break(trial, void):
    found = [*(("V", file, key) for _, file, key in void), *run_classes(trial, {reason for reason, _, _ in void}),
             *grade_classes(trial)]
    found = [row for row in found if row[0] not in SKIPPED[trial.record["level"]]]
    names = list(dict.fromkeys(name for name, _, _ in found)) or ["OK"]
    is_kit = trial.arm.endswith("-kit")
    owners = {"K1": "kit", "K2": "kit", "D": "kit" if is_kit else None, "H1": "harness", "H2": "harness"}
    result = {"class": names[0], "all": names, "owner_hint": owners.get(names[0]),
              "evidence": [{"file": file, "key": key} for _, file, key in found],
              "kit": kit(trial) if is_kit else None, "skills_read": skills_read(trial)}
    (trial.dir / "break.json").write_text(json.dumps(result, indent=2) + "\n")
    return result


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("trial", help="the folder of a finished trial, graded unless it is void")
    trial = Trial(parser.parse_args(argv).trial)
    parity, void = write_parity(trial)
    result = write_break(trial, void)
    print(json.dumps({"class": result["class"], "all": result["all"], "void_reason": parity["void_reason"]}))


if __name__ == "__main__":
    main()
