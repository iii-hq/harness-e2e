"""The six arms: each one's stack, what it is sent, and what its trial folder holds before the send."""
import ctypes
import hashlib
import json
import os
import re
import shutil
import sys
import time
from pathlib import Path

import yaml

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import lk_signin  # noqa: E402
import lk_stack  # noqa: E402

ARMS = ("claude-cli", "claude-iii", "claude-kit", "codex-cli", "codex-iii", "codex-kit")
STACKS, MODELS, NOTE = HERE / "stacks", HERE / "models.json", HERE / "iii-note.txt"
KIT_PROFILE = HERE / "agents/lookout-kit.md"
TRUST = HERE.parents[1] / "tests/python/fixtures/lookout/claude-trust.json"


class BaseKitMissing(RuntimeError):
    pass


def stack(arm, port, trial):
    """Writes `<trial>/stack/worker-compose.yaml` and returns its path."""
    family, _ = arm.split("-")
    provider, url = lk_signin.PROVIDERS[family], f"ws://127.0.0.1:{port}"
    folder, sign_in = Path(trial, "stack"), f"{trial}/cred/{provider}"
    folder.mkdir(exist_ok=True)
    containers = yaml.safe_load((STACKS / f"{arm}.yaml").read_text())["containers"]
    worker = containers[f"provider-{provider}"]
    worker["environment"] = {{"claude": "CLAUDE_CONFIG_DIR", "codex": "CODEX_HOME"}[family]: sign_in}
    if family == "claude":
        config = worker.pop("config_override")
        if arm == "claude-cli":
            config["harness"].update(claude=f"{lk_stack.T}/bin/claude", config_dir=sign_in,
                                     state_dir=f"{folder}/claude-code-state",
                                     proxy_port=lk_stack.free_port(exclude=[port]),
                                     claude_args=["--append-system-prompt", NOTE.read_bytes().decode()])
        # Its own folder: in the stack's, where it would run, `ide` takes a config.yaml for its own.
        worker["working_dir"] = f"{folder}/provider-claude-code"
        os.makedirs(worker["working_dir"], exist_ok=True)
        Path(worker["working_dir"], "config.yaml").write_text(json.dumps(config, indent=2) + "\n")
    if arm == "codex-cli":
        containers["acp-client"]["config_override"]["agents"]["codex"]["env"] = {
            **lk_stack.env_map(trial), "CODEX_HOME": sign_in, "CODEX_PATH": f"{lk_stack.T}/bin/codex",
            # acp-client sets this for its built-in Codex only.
            "CODEX_CONFIG": json.dumps({"shell_environment_policy": {"set": {"III_URL": url}}})}
    compose = folder / "worker-compose.yaml"
    # Compose edits this file as text when an agent adds a worker, so each container is one line.
    compose.write_text(f"engine: {json.dumps({'url': url})}\ncontainers:\n" + "".join(
        f"  {name}: {json.dumps(container)}\n" for name, container in containers.items()))
    lock = STACKS / f"{arm}.lock"
    if lock.exists():
        shutil.copyfile(lock, compose.with_suffix(".lock"))
    return str(compose)


def send_payload(arm, session_id, message, M, effort, root, allow_ask=False):
    """The `harness::send` of the trial: one per session, so a repeated call starts no second turn."""
    family, kind = arm.split("-")
    model = json.loads(MODELS.read_text())[family][M]
    options = {"thinking_level": effort, "metadata": {"fs_scope": {"root": root}}}
    payload = {"session_id": session_id, "message": message, "idempotency_key": f"lookout-{session_id}",
               "options": options}
    if kind == "cli":
        return {**payload, "harness": {"claude": "claude-code", "codex": "acp-codex"}[family], "model": model["cli"]}
    options.update(agent={"iii": "default", "kit": "lookout-kit"}[kind], max_turns=100000, functions={
        "allow": ["*"],
        "deny": [*([] if allow_ask else ["harness::ask"]), "auth::*", "provider::*::auth::*", "secrets::*"]})
    return {**payload, "provider": lk_signin.PROVIDERS[family], "model": model["iii"]}


def claude_home(trial, session_id, engine_url, token_in_env=False):
    """What Claude Code reads in `claude-cli`, whose harness starts it with almost no environment.

    `token_in_env` is the fallback for a Claude Code that refuses the trial's `.credentials.json`.
    """
    if not TRUST.exists():
        raise RuntimeError(f"{TRUST} is missing: capture it from a live Claude Code (plan, Task 11, Step 1)")
    folder = Path(trial, "cred/claude-code")
    env = {**lk_stack.env_map(trial), "III_URL": engine_url, "III_SESSION_ID": session_id,
           "III_HARNESS_ID": "claude-code"}
    if token_in_env:
        login = json.loads((folder / ".credentials.json").read_text())
        env["CLAUDE_CODE_OAUTH_TOKEN"] = login["claudeAiOauth"]["accessToken"]
    (folder / "settings.json").write_text(
        json.dumps({"env": env, "permissions": {"deny": ["AskUserQuestion"]}}, indent=2) + "\n")
    trust = json.loads(TRUST.read_text().replace("<FOLDER>", os.path.realpath(f"{trial}/work")))
    state = folder / ".claude.json"
    before = json.loads(state.read_text()) if state.exists() else {}
    state.write_text(json.dumps({**before, **trust}, indent=2) + "\n")


def skip_permissions(port):
    lk_stack.call(port, "harness::chat-settings::set", {"patch": {"claude_code": {"skip_permissions": True}}})


def _sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest() if path.exists() else None


def _installed(trial, kit):
    """The kit's entry in `kits.lock`, which iii-directory writes after the kit's files."""
    lock = Path(trial, "stack/kits.lock")
    return yaml.safe_load(lock.read_text())["kits"].get(kit) if lock.exists() else None


def base_kit(trial, timeout_s=180):
    """Waits for the kit iii-directory installs by itself; its version and the digest of each file."""
    deadline = time.monotonic() + timeout_s
    while not (kit := _installed(trial, "iii/base")):
        if time.monotonic() >= deadline:
            raise BaseKitMissing(f"kits.lock does not list iii/base after {timeout_s} s")
        time.sleep(1)
    files = {path: file["sha256"] for path, file in kit["files"].items()}
    profile = "agents/default.md"
    if profile not in files or _sha256(Path(trial, "stack", profile)) != files[profile]:
        raise BaseKitMissing("agents/default.md is not the file iii/base installs")
    return {"version": kit["version"], "files": files}


def install_kit(port, trial, version="0.2.7", effort="high"):
    """Installs the published workflow kit; every profile of it then runs at the arm's effort."""
    answer = lk_stack.call(port, "directory::download-kit", {"kit": f"iii/workflow@{version}", "apply": True},
                           timeout_ms=1200000)
    kit = _installed(trial, "iii/workflow")
    if not kit or kit["version"] != version:
        raise RuntimeError(f"iii/workflow {version} is not installed, kits.lock has {kit and kit['version']}: "
                           f"{answer.get('message')}")
    folder, digests = Path(trial, "stack"), {}
    for path in kit["files"]:
        file = folder / path
        digests[path] = {"before": _sha256(file)}
        if path.startswith("agents/"):
            head, body = re.match(r"---\n(.*?\n)---\n(.*)", file.read_text(), re.S).groups()
            head = re.sub(r"(?m)^reasoning_effort:.*\n", "", head)
            file.write_text(f"---\n{head}reasoning_effort: {effort}\n---\n{body}")
        digests[path]["after"] = _sha256(file)
    shutil.copyfile(KIT_PROFILE, folder / "agents" / KIT_PROFILE.name)
    (folder / "kit-digests.json").write_text(json.dumps({"version": version, "files": digests}, indent=2) + "\n")


def unwalled(pids, canary):
    """The processes whose own sandbox does not deny them a read of `canary`; one that ended counts as held."""
    if sys.platform != "darwin":
        raise RuntimeError("only macOS can say what a process's sandbox denies")
    check = ctypes.CDLL("/usr/lib/libSystem.B.dylib").sandbox_check
    # The path is a variadic argument: only the three before it may be declared.
    check.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int]
    path = ctypes.c_char_p(os.path.realpath(canary).encode())
    # SANDBOX_FILTER_PATH | SANDBOX_CHECK_NO_REPORT; 1 is "denied", and an error is not.
    return [pid for pid in pids if check(pid, b"file-read-data", 1 | 0x40000000, path) != 1]
