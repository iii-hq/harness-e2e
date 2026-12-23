#!/usr/bin/env python3
"""The sign-in a trial is handed, and the check that each program accepts it.

`lk_signin.py --family claude|codex --out signin.json` asks for no generation. It prints and
records no token.
"""
import argparse
import json
import os
import re
import stat
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

import yaml

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import exact_stack_campaign  # noqa: E402
import lk_reach  # noqa: E402
import lk_stack  # noqa: E402

PROVIDERS = {"claude": "claude-code", "codex": "openai-codex"}
# The list provider-claude-code shows when the backend refuses discovery (its src/curated.rs).
CLAUDE_FALLBACK = [f"claude-code/claude-{name}" for name in
                   ("opus-4-8", "sonnet-4-6", "fable-5", "mythos-5", "haiku-4-5")]


def _claude_token():
    """The token, and the expiry in epoch seconds when a second line states its date."""
    lines = Path(lk_stack.CRED, "claude-token").read_text().split("\n")
    lines = [line.strip() for line in lines if line.strip()]
    if len(lines) not in (1, 2) or not re.fullmatch(r"[\w.~+/=-]+", lines[0], re.ASCII):
        raise ValueError("claude-token must hold the token on one line and, if known, its expiry date on a second")
    if len(lines) == 1:
        return lines[0], None
    try:
        date = datetime.fromisoformat(lines[1])
    except ValueError:  # its message would quote the line, which may be half a token
        raise ValueError("the second line of claude-token is not an ISO date") from None
    return lines[0], (date if date.tzinfo else date.replace(tzinfo=timezone.utc)).timestamp()


def _codex_login():
    home = Path(lk_stack.CRED, "codex-home")
    if not (home / "auth.json").exists():
        record = home / "moved-to"
        raise RuntimeError(f"{home}/auth.json is missing: " + (
            f"it was moved to the trial {record.read_text().strip()}" if record.exists() else "run codex login"))
    try:
        login = json.loads((home / "auth.json").read_text())
    except ValueError:
        raise ValueError(f"{home}/auth.json is not JSON") from None
    if login.get("auth_mode") != "chatgpt":
        raise ValueError(f"{home}/auth.json is not a ChatGPT login")
    return login["tokens"]


def credential(family, trial, limit_min=240, move_codex_login=False):
    """Writes `<trial>/cred/` and returns evidence without the token.

    `move_codex_login` is the fallback for a Codex CLI that refuses a login with no refresh token: the
    dedicated login itself moves into the trial, and the caller runs `give_back` in a `finally`.
    """
    provider = PROVIDERS[family]
    if move_codex_login and family != "codex":
        raise ValueError("only the Codex login can be moved")
    if family == "claude":
        source = "claude-token"
        token, expires = _claude_token()
        environ = {"CLAUDE_CODE_ACCESS_TOKEN": token}
        if expires is not None:
            environ["CLAUDE_CODE_EXPIRES_AT"] = str(max(0, int(expires * 1000)))
    else:
        source = "codex-home/auth.json, moved" if move_codex_login else "codex-home/auth.json"
        tokens = _codex_login()
        environ = {"CODEX_ACCESS_TOKEN": tokens["access_token"], "CODEX_ACCOUNT_ID": tokens["account_id"]}
        expires = exact_stack_campaign.jwt_claims(tokens["access_token"]).get("exp")
        if not isinstance(expires, (int, float)):
            raise ValueError("the Codex access token states no expiry")
    if expires is not None and expires < time.time() + (limit_min + 30) * 60:
        raise ValueError(f"the {family} token ends before the limit of {limit_min} minutes plus 30: sign in again")
    os.mkdir(f"{trial}/cred")
    _, evidence = exact_stack_campaign.subscription_login(
        {"suite": {"subject": {"provider": provider}}, "runtime": {}},  # a Lookout stack withholds no credential
        {**environ, "HARNESS_E2E_RUN_TIMEOUT_SECONDS": str(limit_min * 60)}, Path(trial, "cred"), time.time())
    if family == "codex":
        folder, home = Path(trial, "cred", provider), Path(lk_stack.CRED, "codex-home")
        # apps: the login's hosted apps (mail, drive and others) run at the provider, where the wall has no say.
        (folder / "config.toml").write_text(
            'sandbox_mode = "danger-full-access"\napproval_policy = "never"\n\n[features]\napps = false\n')
        if move_codex_login:
            (home / "moved-to").write_text(f"{os.path.realpath(trial)}\n")
            # A rename, so that two copies never exist: the store and the trial share a volume.
            os.replace(home / "auth.json", folder / "auth.json")
    return {**evidence, "source": source}


def give_back(trial):
    """Moves the Codex login that `trial` holds back into the credential store."""
    home, trial = Path(lk_stack.CRED, "codex-home"), os.path.realpath(trial)
    if (home / "auth.json").exists():
        raise RuntimeError(f"{home}/auth.json exists: not replaced")
    if (home / "moved-to").read_text().strip() != trial:
        raise RuntimeError(f"the Codex login was not moved to {trial}")
    login = f"{trial}/cred/openai-codex/auth.json"
    # The agent could write there: a link in the store would lead the next sign-in to another login.
    if not stat.S_ISREG(os.lstat(login).st_mode):
        raise RuntimeError(f"{login} is not a regular file: not given back")
    os.rename(login, home / "auth.json")


def checked(trial, check):
    """One line of signin.json: a failure is recorded, and the trial's tokens are replaced."""
    try:
        line = check(trial)
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as e:
        line = {"ok": False, "error": f"{type(e).__name__}: {e}"}
    text = json.dumps(line)
    for path, block in (("claude-code/.credentials.json", "claudeAiOauth"), ("openai-codex/auth.json", "tokens")):
        file = Path(trial, "cred", path)
        for key, value in (json.loads(file.read_text())[block] if file.exists() else {}).items():
            if "token" in key.lower() and value:
                text = text.replace(value, "<redacted>")
    return json.loads(text)


def _run(trial, variable, provider, *argv):
    return subprocess.run([*lk_stack.wall(trial), *argv], cwd=f"{trial}/work", stdin=subprocess.DEVNULL,
                          env={**lk_stack.env_map(trial), variable: f"{trial}/cred/{provider}"},
                          capture_output=True, text=True, timeout=120)


def claude_status(trial):
    folder = Path(trial, "cred/claude-code")
    for path in (".credentials.json", "settings.json env"):
        if path != ".credentials.json":
            token = json.loads((folder / ".credentials.json").read_text())["claudeAiOauth"]["accessToken"]
            (folder / "settings.json").write_text(json.dumps({"env": {"CLAUDE_CODE_OAUTH_TOKEN": token}}))
        p = _run(trial, "CLAUDE_CONFIG_DIR", "claude-code", "claude", "auth", "status")
        try:
            status = json.loads(p.stdout)
        except ValueError:
            status = {}
        if status.get("loggedIn") is True:
            break
    line = {"ok": status.get("loggedIn") is True, "authMethod": status.get("authMethod"),
            "subscriptionType": status.get("subscriptionType"), "path": path}
    if not line["ok"]:
        line["says"] = f"exit {p.returncode}: {(p.stderr or p.stdout).strip()}"
    return line


def codex_status(trial):
    p = _run(trial, "CODEX_HOME", "openai-codex", "codex", "login", "status")
    says = (p.stdout + p.stderr).strip()
    return {"ok": p.returncode == 0 and "Logged in using ChatGPT" in says, "says": says}


def _provider(trial, family, workers, **fields):
    name = f"provider-{PROVIDERS[family]}"
    variable = {"claude": "CLAUDE_CONFIG_DIR", "codex": "CODEX_HOME"}[family]
    # The versions the family's trial stack pins: a newer release can treat the same login another way.
    pinned = yaml.safe_load((HERE / f"stacks/{family}-iii.yaml").read_text())["containers"]
    containers = {w: {"worker": f"package://{w}", "version": pinned[w]["version"]} for w in (*workers, name)}
    containers[name].update(start_after=list(workers), **fields,
                            environment={variable: f"{trial}/cred/{PROVIDERS[family]}"})
    return lk_reach.engine(trial, containers)


def _models(port, family):
    answer = lk_reach.wait(port, "router::models::list", {"provider": PROVIDERS[family]}, lambda a: a["models"])
    return [model["id"] for model in answer["models"]]


def claude_provider(trial):
    # The worker reads `./config.yaml` and not the configuration service: this one turns its Chat harness off.
    folder = Path(trial, "provider-claude-code")
    folder.mkdir(exist_ok=True)
    (folder / "config.yaml").write_text("harness: {enabled: false}\n")
    with _provider(trial, "claude", ("state", "llm-router"), working_dir=str(folder)) as port:
        models = _models(port, "claude")
    return {"ok": bool(set(models) - set(CLAUDE_FALLBACK)), "models": models}


def codex_provider(trial):
    with _provider(trial, "codex", ("state", "secrets", "llm-router")) as port:
        auth = lk_reach.wait(port, "provider::openai-codex::auth::status", {},
                             lambda a: a["status"] == "authenticated")
        models = _models(port, "codex")
    return {"ok": auth["status"] == "authenticated" and auth["source"] == "local" and bool(models),
            "status": auth["status"], "source": auth["source"], "models": models}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--family", choices=PROVIDERS, required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--move-codex-login", action="store_true",
                        help="after the Codex CLI refused the login without a refresh token, and on the owner's word: "
                             "check it with the dedicated login itself, moved into the trial and back")
    args = parser.parse_args()
    if args.move_codex_login and args.family != "codex":
        parser.error("--move-codex-login is for the codex family")
    trial = f"{lk_stack.ROOT}/signin-{args.family}-{time.strftime('%Y%m%dT%H%M%S')}"
    lk_stack.make_trial(trial)
    report = {"family": args.family, "credential": credential(args.family, trial)}
    if args.family == "claude":
        report["lines"] = {"claude auth status": checked(trial, claude_status),
                           "provider-claude-code": checked(trial, claude_provider)}
    else:
        provider = checked(trial, codex_provider)  # never with the moved login
        if args.move_codex_login:
            trial += "-moved"
            lk_stack.make_trial(trial)
            try:
                report["credential"] = credential("codex", trial, move_codex_login=True)
                status = checked(trial, codex_status)
            finally:
                if not Path(lk_stack.CRED, "codex-home/auth.json").exists():
                    give_back(trial)
        else:
            status = checked(trial, codex_status)
        status["path"] = "moved auth.json" if args.move_codex_login else "access token only"
        report["lines"] = {"codex login status": status, "provider-openai-codex": provider}
    Path(args.out).write_text(json.dumps(report, indent=2) + "\n")
    for name, line in report["lines"].items():
        print("OK  " if line["ok"] else "FAIL", name)
    return 0 if all(line["ok"] for line in report["lines"].values()) else 1


if __name__ == "__main__":
    sys.exit(main())
