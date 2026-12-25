#!/usr/bin/env bash
set -Eeuo pipefail
export III_TELEMETRY_ENABLED=false

: "${HARNESS_E2E_CONTRACT:?HARNESS_E2E_CONTRACT (the campaign contract file) is required}"
: "${HARNESS_E2E_CAMPAIGN_GROUP_ID:?HARNESS_E2E_CAMPAIGN_GROUP_ID is required}"

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
launcher="$script_dir/${BASH_SOURCE[0]##*/}"
repo_root=$(cd -- "$script_dir/.." && pwd)
contract_tool="$repo_root/scripts/exact_stack_campaign.py"
# Set by the execution's preparation: assemble the stack once through
# compose::add, export only its manifest and worker-compose.lock to the
# artifact directory, and stop there. Groups then start that stack frozen.
assemble_only=${HARNESS_E2E_ASSEMBLE_ONLY:-}
artifact_dir=${HARNESS_E2E_ARTIFACTS_DIR:-"$repo_root/target/harness-e2e-shadow"}
engine_port=${HARNESS_E2E_ENGINE_PORT:-49134}
# How long the engine, Compose and the runner each have to become ready, in
# seconds of wall clock. Each readiness probe answers within probe_ms or
# counts as not ready yet, so a probe that hangs never stretches the wait.
wait_seconds=${HARNESS_E2E_WAIT_SECONDS:-300}
probe_ms=5000
# A group that fails before any run started is tried once more, this long
# after the first attempt; HARNESS_E2E_GROUP_ATTEMPT is the launcher's own.
retry_delay_seconds=60
group_attempt=${HARNESS_E2E_GROUP_ATTEMPT:-1}
admission_timeout_seconds=${HARNESS_E2E_ADMISSION_TIMEOUT_SECONDS:-180}
compose_add_timeout_seconds=${HARNESS_E2E_COMPOSE_ADD_TIMEOUT_SECONDS:-600}
run_timeout_seconds=${HARNESS_E2E_RUN_TIMEOUT_SECONDS:-10800}
# How long the stack's workers have to take their keys from its vault.
vault_wait_seconds=60
kanban_bootstrap=${HARNESS_E2E_KANBAN_BOOTSTRAP:-"$repo_root/scripts/kanban_eval/bootstrap.py"}

# A process's environment is readable by every process of its user, the
# subject's shell included: the launcher hands itself what the group received
# in a private file and runs again without it, or any catalog name.
if [[ -z "${HARNESS_E2E_CREDENTIALS_FILE:-}" ]]; then
  handoff=$(mktemp "${TMPDIR:-/tmp}/harness-e2e-handoff.XXXXXX")
  dropped=$(python3 "$contract_tool" credentials-handoff --output "$handoff") || { rm -f -- "$handoff"; exit 2; }
  drop=()
  for name in $dropped; do drop+=(-u "$name"); done
  exec env "${drop[@]}" HARNESS_E2E_CREDENTIALS_FILE="$handoff" bash "$launcher"
fi
# Until cleanup takes over, no exit leaves the handoff file behind.
trap 'rm -f -- "$HARNESS_E2E_CREDENTIALS_FILE"' EXIT

case "$artifact_dir" in
  "$repo_root"/target/*) ;;
  *) echo "HARNESS_E2E_ARTIFACTS_DIR must be below $repo_root/target" >&2; exit 2 ;;
esac
mkdir -p "$artifact_dir"
artifact_dir=$(cd "$artifact_dir" && pwd -P)
case "$artifact_dir" in
  "$repo_root"/target/*) ;;
  *) echo "artifact directory escapes the canonical target directory" >&2; exit 2 ;;
esac
contract_path="$artifact_dir/stack-lock.json"
contract_asset_root=$(realpath "$(dirname "$HARNESS_E2E_CONTRACT")/../kit-assets" 2>/dev/null || true)
# Where prepare_execution.py runtime fetched each `commit:` kit: <sha>/<repository>/<folder>.
kit_source_root=$(realpath -m "$(dirname "$HARNESS_E2E_CONTRACT")/../kit-sources")
# A file, not a variable: the contract carries the assembled stack and its
# lock, which outgrow what one environment string may hold.
cp "$HARNESS_E2E_CONTRACT" "$contract_path"
python3 "$contract_tool" validate --contract "$contract_path" >/dev/null

campaign_group_id=$HARNESS_E2E_CAMPAIGN_GROUP_ID
jq -e --arg group "$campaign_group_id" \
  '.suite.groups | any(.id == $group)' \
  "$contract_path" >/dev/null
project_template=$(jq -r '.runtime.template.id // empty' "$contract_path")
kits_requested=$(jq -r '.runtime.kits.requested // [] | length' "$contract_path")
if [[ -n "$assemble_only" ]]; then
  [[ "${kits_requested:-0}" != 0 ]] || project_template=""
fi
# A stack the execution already assembled starts from its lock; a template
# project is assembled here, pinned to the versions that lock resolved.
frozen=false
if [[ -z "$project_template" ]] && jq -e '.runtime.lock != null' "$contract_path" >/dev/null; then
  frozen=true
fi
# The Directory serves the project's own agents and skills when the suite
# names an agent profile or the template ships some (the template scaffold
# says). Otherwise it runs as the stack declares it and downloads the skills of
# every worker installed, those the subject adds too (Linkly).
profile_assets=$(jq -r '.suite.agent_profile != null' "$contract_path")
(( ${kits_requested:-0} == 0 )) || profile_assets=true
seed=$(jq -r '.suite.seed' "$contract_path")
execution_id=$(jq -r '.execution_id' "$contract_path")
short_execution=${execution_id%%-*}
# Compose derives every configuration id it creates itself (dependency
# containers it adds) as `<namespace>-<container>` and refuses anything over
# 64 characters, as does the engine. The longest worker name it adds today is
# 21 characters (`provider-openai-codex`), so the namespace stays within 40:
# the bare group id when it fits, else a stable prefix plus a digest.
namespace="e2e-${short_execution}-${campaign_group_id#case-}"
if (( ${#namespace} > 40 )); then
  namespace="${namespace:0:33}-$(printf '%s' "$campaign_group_id" | sha256sum | cut -c1-6)"
fi

# HARNESS_E2E_SUBJECT_CONFINEMENT=landlock starts the subject's shell, the ide
# worker and every command it runs, unable to read, list or execute what the
# evaluator keeps on disk: this checkout and the runtime tree, but for the
# evaluation directory, the iii CLI and ide's own data
# (scripts/confine_subject.py). The subject still reads all of the temp dir,
# so the runtime tree is then made under a directory of the group's own.
subject_confinement=${HARNESS_E2E_SUBJECT_CONFINEMENT:-}
[[ -z "$assemble_only" ]] || subject_confinement=""
case "$subject_confinement" in
  "" | landlock) ;;
  *) echo "HARNESS_E2E_SUBJECT_CONFINEMENT is landlock or empty, not $subject_confinement" >&2; exit 2 ;;
esac
runtime_parent=${TMPDIR:-/tmp}
if [[ -n "$subject_confinement" ]]; then
  runtime_parent=${HARNESS_E2E_RUNTIME_PARENT:?subject confinement needs HARNESS_E2E_RUNTIME_PARENT, a directory of its own outside the temp dir}
  # A rule opens only what is below its path, so a directory above a closed
  # one gets none: what the subject made later in its temp dir or its home
  # would be closed to it.
  for closed in "$repo_root" "$runtime_parent"; do
    for open in "${TMPDIR:-/tmp}" "${HOME:-}"; do
      # `/` holds everything: its path is cut to nothing, not left as `//`.
      open_path=$(realpath -m -- "${open:-/}")
      if [[ -n "$open" && "$(realpath -m -- "$closed")/" == "${open_path%/}/"* ]]; then
        echo "subject confinement cannot close $closed inside $open, where the subject works" >&2
        exit 2
      fi
    done
  done
fi
run_root=$(mktemp -d "$runtime_parent/harness-e2e-compose.XXXXXX")
project_dir="$run_root/project"
evaluation_dir="$run_root/evaluation"
engine_config="$project_dir/iii.config.yaml"
# Compose injects the manifest's parent as III_COMPOSE_DIR and uses it as
# package containers' default cwd. Moving only daemon state is insufficient:
# data/secrets and other project-relative runtime would still be uploaded.
compose_file="$project_dir/worker-compose.yaml"
compose_working_dir="$project_dir"
# TMPDIR is configurable; check the actual manifest as well as both roots
# before any provider credential or Compose state is written into them.
if ! python3 "$contract_tool" validate-layout \
  --artifact-root "$artifact_dir" --runtime-root "$run_root" --allowed-root "$repo_root/target" \
  --compose "$compose_file"; then
  rmdir -- "$run_root"
  exit 2
fi
compose_state="$run_root/compose-state"
tools_dir="$run_root/bin"
# Outside the project, under a secrets/ folder ide refuses to coder::* and
# shell::fs::*: the staging file the stack's vault imports from, deleted once
# it holds the keys, with the vault's master key and a subscription login.
env_file="$run_root/secrets/all.env"
# The worker's native execution tree is evidence, not disposable runtime state.
# Keep it below the uploaded artifact root so a failed results-get or process
# cleanup cannot erase already committed runs and journal events.
e2e_data="$artifact_dir/native"
engine_url="ws://127.0.0.1:${engine_port}"
mkdir -p "$project_dir" "$compose_state" "$tools_dir" "$e2e_data" "${env_file%/*}" \
  "$evaluation_dir" "$artifact_dir/logs" "$artifact_dir/stack"
chmod 700 "$compose_state" "${env_file%/*}"
# A second attempt says so where a reader of the group looks first: the
# attempt, and why the first one failed (its failure.json, under attempts/1).
if ((group_attempt > 1)); then
  { cat "$artifact_dir/attempts/1/failure.json" 2>/dev/null || true; } \
    | jq -s --argjson attempt "$group_attempt" '{attempt: $attempt, earlier_attempts: .}' \
    >"$artifact_dir/stack/attempt.json" \
    || jq -n --argjson attempt "$group_attempt" '{attempt: $attempt}' >"$artifact_dir/stack/attempt.json"
fi

iii_bin="$tools_dir/iii"
# The stderr of the last `iii trigger`, and the function it called when that
# call failed: what iii answered is the cause a failure record gives.
iii_stderr="$run_root/iii-stderr.log"
iii_failed="$run_root/iii-failed-function"
engine_pid=""
compose_pid=""
compose_started=false
compose_down=false
run_started=false
failure_phase=cli_install
failure_reason=""
failure_line=""

log() {
  printf '\n[%s] %s\n' "$(date -u +%H:%M:%S)" "$*" >&2
}

fail() {
  failure_reason=$1
  printf '[FAIL] %s\n' "$failure_reason" >&2
  return 1
}

capture_processes() {
  local output=$1
  ps -eo pid=,ppid=,comm=,args= --no-headers | jq -Rn \
    '[inputs | capture("^\\s*(?<pid>[0-9]+)\\s+(?<ppid>[0-9]+)\\s+(?<comm>\\S+)\\s*(?<args>.*)$") | {pid:(.pid|tonumber),ppid:(.ppid|tonumber),comm,args}]' \
    >"$output"
}

# iii_trigger TIMEOUT_MS FUNCTION [ARGS...]: one call into the engine. A CLI
# that hangs past its own timeout is stopped a second later; in the
# foreground, so an interrupt reaches it as it reaches the launcher. Its
# stderr is passed on as it came, after the call; when the call fails, the
# function stays named in $iii_failed until a later call succeeds or the
# launcher tolerates the failure.
iii_trigger() {
  local timeout_ms=$1 function_id=$2 status=0
  shift 2
  timeout --foreground -k 1 $((timeout_ms / 1000 + 1)) "$iii_bin" trigger "$function_id" \
    --engine "$engine_url" --timeout-ms "$timeout_ms" "$@" 2>"$iii_stderr" || status=$?
  cat "$iii_stderr" >&2
  if ((status == 0)); then
    rm -f "$iii_failed"
  else
    printf '%s' "$function_id" >"$iii_failed"
  fi
  return "$status"
}

compose_trigger() {
  local function_id=$1
  shift
  iii_trigger 600000 "$function_id" --namespace "$namespace" "${compose_cli_args[@]}" "$@"
}

start_compose() {
  local payload=$1 attempt receipt error_log status delay
  for attempt in 1 2 3; do
    receipt="$artifact_dir/stack/up-attempt-$attempt.json"
    error_log="$artifact_dir/logs/compose-up-attempt-$attempt.log"
    if compose_trigger compose::up --json "$payload" >"$receipt" 2>"$error_log"; then
      cat "$error_log" >&2
      cp "$receipt" "$artifact_dir/stack/up.json"
      return 0
    else
      status=$?
    fi
    cat "$error_log" >&2
    cp "$receipt" "$artifact_dir/stack/up.json"
    if ! grep -q 'PACKAGE_DOWNLOAD_FAILED' "$error_log" ||
       ! grep -Eqi 'HTTP([^0-9]|status)*(429|5[0-9]{2})\b|status([^0-9])*(429|5[0-9]{2})\b|timed?[ -]?out|timeout|connection (reset|refused|closed|aborted)|error sending request|dns error|tcp connect error' "$error_log"; then
      failure_reason="compose::up failed on attempt $attempt; see logs/compose-up-attempt-$attempt.log"
      return "$status"
    fi
    if ((attempt == 3)); then
      failure_reason="compose::up exhausted 3 attempts after transient package download failures; see logs/compose-up-attempt-3.log"
      return "$status"
    fi
    delay=$((attempt * 5))
    log "compose::up package download failed transiently on attempt $attempt/3; retrying in ${delay}s"
    sleep "$delay"
  done
}

project_trigger() {
  local function_id=$1
  local payload=$2
  local timeout_ms=${3:-30000}
  iii_trigger "$timeout_ms" "$function_id" --namespace "$namespace" --json "$payload"
}

load_profile_assets() {
  local package worker request receipt error_log skill_namespace skill_relative
  mkdir -p "$artifact_dir/stack/skills"
  while IFS= read -r package; do
    worker=$(jq -r '.worker' <<<"$package")
    request=$(jq -c '{worker,version}' <<<"$package")
    receipt="$artifact_dir/stack/skills/$worker.json"
    error_log="$artifact_dir/stack/skills/$worker.log"
    if project_trigger directory::skills::download_from_registry "$request" 60000 >"$receipt" 2>"$error_log"; then
      jq -e --arg version "$(jq -r '.version' <<<"$package")" '.source.version == $version' "$receipt" >/dev/null
      while IFS=$'\t' read -r skill_namespace skill_relative; do
        case "$skill_namespace:$skill_relative" in
          :*|.:*|..:*|*/*:*|*:/*|*:..|*:../*|*:*/../*|*:*/..) fail "Pinned skill receipt contains an unsafe path" ;;
        esac
        [[ -f "$project_dir/.iii/registry-skills/$skill_namespace/$skill_relative" ]] \
          || fail "Pinned skill $skill_namespace/$skill_relative was not written below the frozen skill root"
      done < <(jq -r '.namespace as $namespace | .skills_written[]? | [$namespace, .] | @tsv' "$receipt")
    else
      # A worker may legitimately publish no skill bundle. Other failures must
      # not turn a requested profile into an execution with different assets.
      grep -q 'D310 not_found:.*has no published skills bundle' "$receipt" "$error_log" \
        || fail "Could not load pinned skills for $worker"
      rm -f "$iii_failed"
    fi
  done < <(jq -c '.[]' "$artifact_dir/stack/declared-workers.json")
  # Registry bundles may also contain profiles. The explicitly selected
  # template owns collisions; restore its files after the versioned downloads.
  for folder in agents skills; do
    if [[ -d "$run_root/template-assets/$folder" ]]; then
      mkdir -p "$project_dir/$folder"
      cp -R "$run_root/template-assets/$folder/." "$project_dir/$folder/"
    fi
  done
}

wait_for_profiles() {
  local profile_id agent_request agent_deadline receipt error_log
  mkdir -p "$artifact_dir/stack/profiles"
  while IFS= read -r profile_id; do
    [[ -n "$profile_id" ]] || continue
    agent_request=$(jq -cn --arg id "$profile_id" '{id:$id}')
    receipt="$artifact_dir/stack/profiles/$profile_id.json"
    error_log="$artifact_dir/stack/profiles/$profile_id.log"
    agent_deadline=$((SECONDS + 120))
    until project_trigger directory::agents::get "$agent_request" 30000 >"$receipt" 2>"$error_log" \
        && jq -e --arg id "$profile_id" '.id == $id and (.inheritance_error == null)
          and ((.unknown_skills // []) | length == 0)' "$receipt" >/dev/null; do
      ((SECONDS < agent_deadline)) || fail \
        "Directory profile $profile_id has unresolved inheritance or skills after 120s"
      sleep 2
    done
    # A function the stack does not run is a Directory warning: the Harness
    # renders it unavailable, and the receipt keeps it.
    if jq -e '(.unknown_functions // []) | length > 0' "$receipt" >/dev/null; then
      log "Directory profile $profile_id names functions this stack does not run: $(jq -c '.unknown_functions' "$receipt")"
    fi
  done
}

# `compose::add` may either finish synchronously or return an asynchronous
# admission receipt. A receipt is not proof that project assembly succeeded,
# so follow the typed operation until it reaches a terminal state.
await_compose_add() {
  local receipt=$1
  local snapshot=$2
  local status
  status=$(jq -r '.status // empty' "$receipt")

  case "$status" in
    ok) return 0 ;;
    accepted) ;;
    *) fail "compose::add answered '${status:-no status}'" ;;
  esac

  local operation_id deadline detail
  operation_id=$(jq -er '.operation_id | select(type == "string" and length > 0)' "$receipt")
  deadline=$((SECONDS + compose_add_timeout_seconds))
  log "compose::add admitted operation $operation_id; waiting for it to settle"

  while ((SECONDS < deadline)); do
    compose_trigger compose::operation "operation_id=$operation_id" >"$snapshot"
    status=$(jq -r '.status // empty' "$snapshot")
    case "$status" in
      succeeded) return 0 ;;
      failed | cancelled)
        detail=$(jq -r '.last_event.detail // .phase // "no detail"' "$snapshot")
        fail "compose::add $status: $detail"
        ;;
      accepted | pending | running) ;;
      *) fail "compose::operation answered '${status:-no status}'" ;;
    esac
    sleep 5
  done

  fail "compose::add did not settle within ${compose_add_timeout_seconds}s"
}

export_compose() {
  python3 "$contract_tool" export-compose \
    --compose "$compose_file" --runtime-root "$run_root" \
    --artifact-root "$artifact_dir" --allowed-root "$repo_root/target" "$@"
}

# Stops a daemon this script started (a session of its own) and reaps it. One
# that does not stop within DAEMON_STOP_SECONDS is killed with its session: on
# 2026-10-26 the engine hung for good destroying its workers ("Shutting down
# engine" without "Engine shutdown complete"), and an unbounded wait held the
# group until the job's timeout, though its results were already written.
DAEMON_STOP_SECONDS=${HARNESS_E2E_DAEMON_STOP_SECONDS:-30}
stop_daemon() {
  local pid=$1 name=$2 log=$3 watchdog
  [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null || return 0
  kill -- "-$pid" 2>/dev/null || kill "$pid" 2>/dev/null || true
  (
    sleep "$DAEMON_STOP_SECONDS"
    if kill -0 "$pid" 2>/dev/null; then
      echo "[harness-e2e] $name did not stop within ${DAEMON_STOP_SECONDS}s; killed" >>"$log"
      kill -KILL -- "-$pid" 2>/dev/null || kill -KILL "$pid" 2>/dev/null
    fi
  ) </dev/null >/dev/null 2>&1 &
  watchdog=$!
  wait "$pid" 2>/dev/null || true
  kill "$watchdog" 2>/dev/null || true
  wait "$watchdog" 2>/dev/null || true
}

cleanup() {
  local status=$?
  local exited=$status
  trap - EXIT INT TERM ERR
  set +e
  # The call that failed, before taking the stack down makes others.
  local failed_call=""
  if [[ -f "$iii_failed" ]]; then
    failed_call=$(<"$iii_failed")
    mv -f "$iii_stderr" "$run_root/failed-call.log"
  fi
  if [[ "$compose_started" == true && "$compose_down" != true ]] && kill -0 "$compose_pid" 2>/dev/null; then
    compose_trigger compose::down "file=$compose_file" >"$artifact_dir/stack/down.json" 2>>"$artifact_dir/logs/compose-commands.log"
    compose_down=true
  fi
  [[ -f "$artifact_dir/stack/down.json" ]] || jq -n \
    --arg phase "$failure_phase" '{status:"not_reached",phase:$phase}' >"$artifact_dir/stack/down.json"
  capture_processes "$artifact_dir/stack/processes-after.json"
  stop_daemon "$compose_pid" "iii compose" "$artifact_dir/logs/compose.log"
  stop_daemon "$engine_pid" "iii engine" "$artifact_dir/logs/engine.log"
  if ((status != 0)); then
    # The phase, and what iii answered when one of its calls failed: its code
    # and the start of its message, not the line of this script.
    local record=(--output "$artifact_dir/failure.json" --phase "$failure_phase" --exit-code "$status"
      --attempt "$group_attempt")
    [[ -z "$failure_reason" ]] || record+=(--reason "$failure_reason")
    [[ -z "$failure_line" ]] || record+=(--line "$failure_line")
    [[ -z "$failed_call" ]] || record+=(--iii-function "$failed_call" --iii-stderr "$run_root/failed-call.log")
    [[ ! -f "$artifact_dir/attempts/1/failure.json" ]] || record+=(--earlier "$artifact_dir/attempts/1/failure.json")
    python3 "$contract_tool" failure "${record[@]}"
  fi
  # Export named regular files, never the runtime tree. Keep the pre-up
  # manifest immutable for compose-evidence; a final snapshot records any
  # later changes, and the adjacent lock is retained byte for byte.
  export_compose --final || status=1
  if [[ -f "$compose_file" && -f "$artifact_dir/stack/add.json" && -f "$artifact_dir/stack/up.json" \
        && -f "$artifact_dir/stack/status.json" && -f "$artifact_dir/stack/workers.json" \
        && -f "$artifact_dir/stack/processes-before.json" && -f "$artifact_dir/stack/processes-during.json" ]]; then
    python3 "$contract_tool" compose-evidence \
      --contract "$contract_path" \
      --compose "$artifact_dir/stack/worker-compose.yaml" \
      --namespace "$namespace" \
      --add "$artifact_dir/stack/add.json" \
      --up "$artifact_dir/stack/up.json" \
      --status "$artifact_dir/stack/status.json" \
      --down "$artifact_dir/stack/down.json" \
      --workers "$artifact_dir/stack/workers.json" \
      --process-before "$artifact_dir/stack/processes-before.json" \
      --process-during "$artifact_dir/stack/processes-during.json" \
      --process-after "$artifact_dir/stack/processes-after.json" \
      --output "$artifact_dir/compose-evidence.json" || status=1
  fi
  local clean=true
  stop_leftovers || clean=false
  rm -rf "$run_root"
  # Before e2e::run nothing of the subject has run: a passing fault of the
  # stack (GitHub answering 500 for an artifact, an engine slow to come up)
  # gets the group one more attempt from a clean start, a minute later. Once
  # e2e::run was called, never: the subject's result is not drawn again.
  # Never after an interruption, never with anything of this attempt still
  # running, and not for preparation, which assembles with tries of its own
  # (scripts/executor.sh). The pause comes first: interrupted during it, the
  # group ends with this attempt's evidence where it is. Then that evidence
  # moves under attempts/1.
  if ((exited != 0 && exited != 130 && exited != 143 && group_attempt == 1)) \
    && [[ "$run_started" == false && -z "$assemble_only" ]]; then
    if [[ "$clean" != true ]]; then
      printf '::warning::%s failed during %s and left processes or containers it could not stop; not trying it again\n' \
        "$campaign_group_id" "$failure_phase" >&2
    else
      printf '::warning::%s failed during %s before any run started; trying the group once more in %ss\n' \
        "$campaign_group_id" "$failure_phase" "$retry_delay_seconds" >&2
      # Cancelled while it waits, the group ends here and its handoff with it.
      # The pause runs in the background: bash defers a trap until a foreground command ends.
      local pause=""
      trap 'kill "$pause" 2>/dev/null; rm -f -- "$HARNESS_E2E_CREDENTIALS_FILE"; trap - INT; kill -INT $$' INT
      trap 'kill "$pause" 2>/dev/null; rm -f -- "$HARNESS_E2E_CREDENTIALS_FILE"; trap - TERM; kill -TERM $$' TERM
      sleep "$retry_delay_seconds" &
      pause=$!
      wait "$pause"
      mkdir -p "$artifact_dir/attempts/1"
      find "$artifact_dir" -mindepth 1 -maxdepth 1 ! -name attempts -exec mv -t "$artifact_dir/attempts/1" -- {} +
      exec env -u HARNESS_E2E_KANBAN_RUNTIME HARNESS_E2E_GROUP_ATTEMPT=2 bash "$launcher"
    fi
  fi
  rm -f -- "${HARNESS_E2E_CREDENTIALS_FILE:-}"
  exit "$status"
}

# The processes of this attempt, by their working directory or command line
# under the private runtime root. awk reads the root from its environment so
# that its own command line does not name it.
runtime_processes() {
  {
    find /proc -mindepth 2 -maxdepth 2 -name cwd \( -lname "$run_root" -o -lname "$run_root/*" \) 2>/dev/null \
      | cut -d/ -f3
    ps -eo pid=,args= | RUNTIME_ROOT=$run_root/ awk 'index($0, ENVIRON["RUNTIME_ROOT"]) {print $1}'
  } | sort -un
}

# What the attempt started and outlived it. Compose starts each worker in a
# process group of its own, without a parent-death signal, so killing the
# engine's and Compose's groups can leave workers running that reconnect to
# whatever engine listens next on the port, under the same namespace. Each
# process of the runtime root is killed, and every container when the Docker
# daemon is the group's own (HARNESS_E2E_OWN_DOCKER, set by
# scripts/executor.sh). Fails when something is still there.
stop_leftovers() {
  local pids containers=""
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    pids=$(runtime_processes)
    if [[ "${HARNESS_E2E_OWN_DOCKER:-}" == 1 ]]; then
      containers=$(docker ps -aq) || return 1
    fi
    [[ -n "$pids$containers" ]] || return 0
    # shellcheck disable=SC2086 # one pid or container id per word
    { [[ -z "$pids" ]] || kill -KILL $pids; [[ -z "$containers" ]] || docker rm -f $containers; } >/dev/null 2>&1
    sleep 0.5
  done
  return 1
}

on_error() {
  local status=$? line=$1
  [[ -n "$failure_line" ]] || failure_line=$line
  return "$status"
}

trap 'on_error "$LINENO"' ERR
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# A process that exits before it is ready says why in its own log, not in the
# probe that then found it gone: the cause is its last error line (its last
# line when none reads as an error), and the probe is not recorded as the call
# that failed.
exited() {
  local said
  said=$(grep -E '^(error|Error)\b|\[(ERROR|FATAL)\]|panicked' "$2" 2>/dev/null | tail -n 1 || true)
  [[ -n "$said" ]] || said=$(grep -v '^[[:space:]]*$' "$2" 2>/dev/null | tail -n 1 || true)
  rm -f "$iii_failed"
  fail "$1 exited before becoming ready${said:+: ${said:0:300}}"
}

wait_for_engine() {
  local response started=$SECONDS
  while ((SECONDS - started < wait_seconds)); do
    kill -0 "$engine_pid" 2>/dev/null || exited "iii engine" "$artifact_dir/logs/engine.log"
    response=$(iii_trigger "$probe_ms" engine::workers::list --json '{}' 2>/dev/null || true)
    jq -e '.workers != null' <<<"$response" >/dev/null 2>&1 && return 0
    sleep 1
  done
  fail "iii engine did not become ready within ${wait_seconds}s (gave up after $((SECONDS - started))s)"
}

wait_for_compose() {
  local started=$SECONDS
  while ((SECONDS - started < wait_seconds)); do
    kill -0 "$compose_pid" 2>/dev/null || exited "iii compose" "$artifact_dir/logs/compose.log"
    if iii_trigger "$probe_ms" compose::list --namespace "$namespace" --json '{}' >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  fail "iii compose did not become ready within ${wait_seconds}s (gave up after $((SECONDS - started))s)"
}

# Whether each consumer has resolved its own secret, in await_vault's
# variables: every granted provider configured from the vault, the judge
# (its status call is what makes it resolve), the vault saying each consumer
# read it, and the subject's provider's catalog, which fills once the provider
# took its key through the router: without it the first turn finds no model.
vault_ready() {
  router=$(project_trigger router::provider::list '{}' "$probe_ms" 2>/dev/null) || return 1
  jq -e --argjson ids "$providers" '[.providers[] | select(.id as $id | $ids | any(. == $id))] as $p
    | ($p | length) == ($ids | length) and ($p | all(.configured == true
      and .credential_source == "secret" and (has("credential_error") | not)))' <<<"$router" >/dev/null || return 1
  if [[ "$judge" == true ]]; then
    status=$(project_trigger judge-typesafe::status '{}' "$probe_ms" 2>/dev/null) || return 1
    jq -e '.configured == true and (has("reason") | not)' <<<"$status" >/dev/null || return 1
  fi
  vault=$(project_trigger secrets::list '{}' "$probe_ms" 2>/dev/null) || return 1
  jq -e --argjson grants "$grants" '[.secrets[] | {key: .name, value: .}] | from_entries as $s
    | $grants | all($s[.name] as $x | $x != null and $x.consumers == .consumers
      and (.consumers | any(. == $x.last_resolved_by)) and ($x.last_resolved_at // "") >= $x.updated_at)' \
    <<<"$vault" >/dev/null || return 1
  [[ -z "$subject" ]] || jq -e '.models | length > 0' <<<"$(project_trigger router::models::list \
    "$(jq -cn --arg provider "$subject" '{provider: $provider}')" "$probe_ms" 2>/dev/null)" >/dev/null
}

# await_vault GRANTS: the vault-grants lines just imported. Nothing restarts:
# the router takes a secret at once (secrets::on-changed), the judge on its
# next call, a provider through the router. Hint and fingerprint stay out of
# the evidence.
await_vault() {
  local grants providers subject judge=false router='{}' status='{}' vault deadline said
  grants=$(jq -sc . <<<"$1")
  providers=$(jq -c --argjson grants "$grants" '[.providers | to_entries[]
    | select(.value as $key | $grants | any(.name == $key)) | .key]' "$repo_root/config/provider-credentials.json")
  subject=$(jq -r '.suite.subject.provider' "$contract_path")
  [[ "$providers" == *"\"$subject\""* ]] || subject=""
  if jq -e 'any(.name == "TYPESAFE_API_KEY")' <<<"$grants" >/dev/null; then judge=true; fi
  deadline=$((SECONDS + vault_wait_seconds))
  until vault_ready; do
    if ((SECONDS >= deadline)); then
      said=$({ jq -r '.providers[]?.credential_error // empty' <<<"$router"; jq -r '.reason // empty' <<<"$status"; } \
        2>/dev/null | paste -sd';' - || true)
      rm -f "$iii_failed"
      fail "the stack's workers did not take their keys from its vault within ${vault_wait_seconds}s: ${said:-no error reported}"
    fi
    sleep 0.5
  done
  rm -f "$iii_failed"
}

capture_processes "$artifact_dir/stack/processes-before.json"

failure_phase=cli_install
cli_version=$(jq -r '.runtime.cli.version' "$contract_path")
cli_asset=$(jq -r '.runtime.cli.asset' "$contract_path")
cli_sha=$(jq -r '.runtime.cli.sha256' "$contract_path" | sed 's/^sha256://')
cli_archive="$run_root/$cli_asset"
cli_url="https://github.com/iii-hq/iii/releases/download/iii/v${cli_version}/${cli_asset}"
log "Downloading exact iii CLI $cli_version"
curl -fsSL --retry 3 --retry-all-errors --retry-delay 5 "$cli_url" -o "$cli_archive"
printf '%s  %s\n' "$cli_sha" "$cli_archive" | sha256sum --check --status
tar -xzf "$cli_archive" -C "$tools_dir"
# What Compose boots a VM worker with, from the same release and beside iii,
# as the installer puts them. Only Compose runs them.
while IFS=$'\t' read -r companion companion_sha; do
  curl -fsSL --retry 3 --retry-all-errors --retry-delay 5 "${cli_url%/*}/$companion" -o "$run_root/$companion"
  printf '%s  %s\n' "${companion_sha#sha256:}" "$run_root/$companion" | sha256sum --check --status
  tar -xzf "$run_root/$companion" -C "$tools_dir"
done < <(jq -r '.runtime.cli.companions[]? | [.asset, .sha256] | @tsv' "$contract_path")
chmod +x "$iii_bin"
export PATH="$tools_dir:$PATH"
observed_cli_version=$("$iii_bin" --version 2>&1)
printf '%s\n' "$observed_cli_version" >"$artifact_dir/iii-version.txt"
[[ "$observed_cli_version" == *"$cli_version"* ]] || fail \
  "iii CLI version mismatch: expected $cli_version, observed $observed_cli_version"
# Stream-following CLIs omit the JSON receipt from stdout. Older pinned CLIs
# already print it and do not recognize --no-follow.
compose_cli_args=()
trigger_help=$("$iii_bin" trigger --help)
if [[ "$trigger_help" == *--no-follow* ]]; then
  compose_cli_args+=(--no-follow)
fi

if [[ "$campaign_group_id" == case-kanban-* ]] && [[ -z "$assemble_only" ]]; then
  fixture_root=${HARNESS_E2E_KANBAN_FIXTURE_ROOT:-"$repo_root/target/kanban-fixture"}
  [[ -f "$kanban_bootstrap" ]] || fail "Kanban bootstrap is unavailable: $kanban_bootstrap"
  [[ -d "$fixture_root/.git" ]] || fail "Kanban fixture checkout is unavailable: $fixture_root"
  kanban_runtime="$run_root/kanban-runtime.json"
  failure_phase=kanban_bootstrap
  python3 "$kanban_bootstrap" \
    --fixture "$fixture_root" --iii "$iii_bin" --runtime-root "$run_root/kanban-runtime" \
    --output "$kanban_runtime" --node "$(realpath "$(command -v node)")" \
    --npm "$(realpath "$(command -v npm)")"
  jq -e 'keys == ["browser-dependencies","browsers","dependencies","fixture","iii","image","node","playwright-module","pnpm"]' \
    "$kanban_runtime" >/dev/null
  export HARNESS_E2E_KANBAN_RUNTIME="$kanban_runtime"
fi

if [[ -n "$project_template" ]]; then
  failure_phase=template_scaffold
  template_root="$repo_root/target/execution-template"
  template_revision=$(jq -er '.runtime.template.revision' "$contract_path")
  [[ "$(git -C "$template_root" rev-parse HEAD)" == "$template_revision" ]] || fail "Execution template revision mismatch"
  "$iii_bin" project init --directory "$project_dir" --template "$project_template" \
    --template-dir "$template_root/iii" --skip-iii >"$artifact_dir/logs/template-scaffold.log" 2>&1
  jq '.runtime.template' "$contract_path" >"$artifact_dir/stack/template.json"
  mkdir -p "$run_root/template-assets"
  for folder in agents skills; do
    if [[ -d "$project_dir/$folder" ]]; then
      cp -R "$project_dir/$folder" "$run_root/template-assets/$folder"
      profile_assets=true
    fi
  done
fi

if (( ${kits_requested:-0} > 0 )) && [[ -z "$assemble_only" ]]; then
  failure_phase=kit_assets
  [[ -n "$contract_asset_root" ]] || fail "Frozen kit assets are unavailable"
  python3 "$contract_tool" restore-kit-assets --contract "$contract_path" \
    --source-root "$contract_asset_root" --project-root "$project_dir"
fi

# Every credential the group received (those HARNESS_E2E_CREDENTIALS names,
# which run_in_image.sh sets from its --env-file, and DEEPSEEK_API_KEY,
# ZAI_API_KEY and TYPESAFE_API_KEY from the environment, now in the handoff
# file), nothing else of it, in a private file outside the project, which the
# stack's vault imports from. No worker reads it. The placeholder a template
# ships is emptied, not filled.
# The model's provider without its key is said out loud and the group still runs.
[[ ! -e "$project_dir/.env" ]] || : >"$project_dir/.env"
: >"$env_file"
chmod 600 "$env_file"
python3 "$contract_tool" credentials-env --contract "$contract_path" --output "$env_file"

# A declared path://./ worker's source sits beside the original manifest; a
# second attempt finds it where the first attempt's stack/ was kept.
local_source_root="$artifact_dir/stack"
if ((group_attempt > 1)) && [[ -d "$artifact_dir/attempts/1/stack" ]]; then
  local_source_root="$artifact_dir/attempts/1/stack"
fi
project_args=(
  --contract "$contract_path"
  --env-file "$env_file"
  --namespace "$namespace"
  --data-dir "$e2e_data"
  --environment "harness-e2e.HARNESS_E2E_RUN_DIR=$evaluation_dir"
  --environment "harness-e2e.HARNESS_E2E_LANE=$(jq -r '.suite.lane' "$contract_path")"
  --environment "harness-e2e.HARNESS_E2E_CAMPAIGN_GROUP=$campaign_group_id"
  --output "$compose_file"
  --local-source-root "$local_source_root"
  --engine-config "$engine_config"
  --engine-port "$engine_port"
)
# The runner replaces their values in every artifact before it hashes it,
# the names the catalog lists and these alike.
credential_names=$(cut -d= -f1 "$env_file" | paste -sd' ' -)
if [[ -n "$credential_names" ]]; then
  project_args+=(--environment "harness-e2e.HARNESS_E2E_CREDENTIALS=$credential_names")
fi
# Without a group the scaffold is the stack the whole suite shares.
if [[ -n "$assemble_only" ]]; then
  project_args+=(--assemble)
else
  project_args+=(--group-id "$campaign_group_id")
fi
if [[ -n "$project_template" ]]; then
  project_args+=(--template-compose "$project_dir/worker-compose.yaml"
    --template-package shell=ide --template-package console=ade)
fi
# The Directory's configuration is per group; the assembled stack has none.
# It also serves this repository's own profiles (config/agents: null-agent,
# the null-canary subject); a template file with the same id wins.
if [[ "$profile_assets" == true ]]; then
  mkdir -p "$project_dir/agents"
  for profile in "$repo_root"/config/agents/*.md; do
    [[ -e "$project_dir/agents/${profile##*/}" ]] || cp "$profile" "$project_dir/agents/"
  done
  project_args+=(--profile-root "$project_dir")
fi
if [[ -n "${HARNESS_E2E_KANBAN_RUNTIME:-}" ]]; then
  project_args+=(--environment "harness-e2e.HARNESS_E2E_KANBAN_RUNTIME=$HARNESS_E2E_KANBAN_RUNTIME")
fi
# Where lookout_build hands its delivery to the host's grader and reads the result back.
if [[ -n "${HARNESS_E2E_LOOKOUT_RESULT_DIR:-}" ]]; then
  project_args+=(--environment "harness-e2e.HARNESS_E2E_LOOKOUT_RESULT_DIR=$HARNESS_E2E_LOOKOUT_RESULT_DIR"
    --environment "harness-e2e.HARNESS_E2E_LOOKOUT_OUT_DIR=$artifact_dir/lookout"
    --environment "harness-e2e.HARNESS_E2E_LOOKOUT_COMPOSE_FILE=$compose_file")
  if [[ -n "${HARNESS_E2E_LOOKOUT_LEVEL:-}" ]]; then
    project_args+=(--environment "harness-e2e.HARNESS_E2E_LOOKOUT_LEVEL=$HARNESS_E2E_LOOKOUT_LEVEL")
  fi
fi
if [[ -n "$subject_confinement" ]]; then
  # ide keeps its turns and UI state under the project and reads them back. A
  # session whose test names no folder would work in the project directory.
  mkdir -p "$project_dir/data/shell" "$project_dir/data/ide" "$evaluation_dir/session"
  rm -f -- "$artifact_dir/stack/subject-confinement.json"
  project_args+=(--subject-deny "$run_root" --subject-deny "$repo_root"
    --subject-allow "$evaluation_dir" --subject-allow "$tools_dir"
    --subject-allow "$project_dir/data/shell" --subject-allow "$project_dir/data/ide"
    --subject-report "$artifact_dir/stack/subject-confinement.json"
    --subject-home "$evaluation_dir/session")
  # A fixture repository the group's git is routed to (scripts/executor.sh) is
  # the task's own input: the subject's clone of it reads that checkout.
  for ((index = 0; index < ${GIT_CONFIG_COUNT:-0}; index++)); do
    route=GIT_CONFIG_KEY_$index
    if [[ "${!route:-}" =~ ^url\.file://(/.*)\.insteadOf$ && -e "${BASH_REMATCH[1]}" ]]; then
      project_args+=(--subject-allow "${BASH_REMATCH[1]}")
    fi
  done
fi
# A subscription provider (openai-codex, claude-code) signs in with the
# access token the group received and nothing else, never a refresh or id
# token: its login is written from CODEX_ACCESS_TOKEN or
# CLAUDE_CODE_ACCESS_TOKEN into the runtime tree, the provider alone is
# pointed at it, and stack/credentials.json says when it expires, without it.
# A token already dead fails the group here; a missing one is a warning.
if [[ -z "$assemble_only" ]]; then
  login=$(python3 "$contract_tool" subscription-login --contract "$contract_path" \
    --root "$run_root/secrets/login" --evidence "$artifact_dir/stack/credentials.json") \
    || { failure_phase=credentials; fail "${login#error: }"; }
  [[ -z "$login" ]] || project_args+=(--environment "$login")
fi
python3 "$contract_tool" project "${project_args[@]}"

# A stack that lists kits holds those and no other. The Directory that
# compose::add starts keeps its default config until the profile roots are set
# further down, and in that time it installs iii/base by itself: the Registry's
# latest, with the skill in a folder the frozen assets leave out, and a lock
# entry that makes the stack's own `iii/base@<version>` answer up_to_date and
# write nothing. `removed` is the lock's own word for a kit the Directory must
# not bring back; installing the kit by name takes the mark away.
if [[ -n "$assemble_only" ]] && (( ${kits_requested:-0} > 0 )) && [[ ! -e "$project_dir/kits.lock" ]]; then
  printf 'version: 1\nkits: {}\nremoved:\n- iii/base\n' >"$project_dir/kits.lock"
fi

# Every worker inherits the compose daemon's environment (iii-compose
# spawn_plan): neither it nor the engine keeps a credential, or where the
# launcher's are. No worker gets one through its environment.
scrub=(-u HARNESS_E2E_CREDENTIALS_FILE)
for name in $credential_names ${HARNESS_E2E_CREDENTIALS:-} \
  $(jq -r '[.providers[], .others[], .subscriptions[]][]' "$repo_root/config/provider-credentials.json"); do
  scrub+=(-u "$name")
done

failure_phase=engine_start
(cd "$project_dir" && exec env "${scrub[@]}" setsid "$iii_bin" -c "$engine_config" --no-update-check) \
  >"$artifact_dir/logs/engine.log" 2>&1 &
engine_pid=$!
wait_for_engine

failure_phase=compose_start
(cd "$compose_working_dir" && exec env "${scrub[@]}" III_COMPOSE_STATE_DIR="$compose_state" setsid "$iii_bin" compose \
  --engine "$engine_url" --namespace "$namespace") \
  >"$artifact_dir/logs/compose.log" 2>&1 &
compose_pid=$!
compose_started=true
wait_for_compose

failure_phase=project_assembly
if [[ "$frozen" == true ]]; then
  jq -n '{status:"skipped",reason:"the execution assembled this stack once; the group starts it from its worker-compose.lock"}' \
    >"$artifact_dir/stack/add.json"
else
  # Without a template every declared worker is asked for and the engine
  # expands each. With one, the template's roles must not be passed — renamed
  # ones would expand into duplicate packages — so only the runner is: it is
  # this repository's addition, and the engine installs what it needs with it.
  add_args=("file=$compose_file")
  if [[ -n "$project_template" ]]; then
    # A runner built from a commit is declared with its dependencies, and
    # then there is nothing to ask for: compose::up starts the project.
    runner_root=$(python3 "$contract_tool" roots --compose "$compose_file" | grep '^harness-e2e@' || true)
    [[ -z "$runner_root" ]] || add_args+=("worker=$runner_root")
  else
    # Except what the executor only needs to exist: the model's provider and
    # the Directory. Harness's graph brings them pinned, and asking for one as
    # well is a second, conflicting spec. Declared, one keeps its pin unasked.
    # So do the dependencies of a worker built from a commit, declared at the
    # versions of its newest release.
    held=" $(jq -r '[.runtime.commits // {} | .[].dependencies[]?] | join(" ")' "$contract_path") "
    # A dependency the stack pins itself (another declared worker starts
    # after it) is held too: asked for, it is a second spec that conflicts
    # with the version the graph that brings it resolves today.
    pinned=" $(python3 "$contract_tool" roots --compose "$compose_file" --dependencies | paste -sd' ' -) "
    ensured=" provider-$(jq -r '.suite.subject.provider' "$contract_path") iii-directory $held $pinned"
    roots=$(python3 "$contract_tool" roots --compose "$compose_file")
    while IFS= read -r root; do
      [[ -z "$root" || "$ensured" == *" ${root%@*} "* ]] || add_args+=("worker=$root")
    done <<<"$roots"
    # Every root built from a commit: its held dependencies are asked for at
    # the exact versions one release graph resolved together.
    if ((${#add_args[@]} == 1)); then
      while IFS= read -r root; do
        [[ -z "$root" || "$held" != *" ${root%@*} "* ]] || add_args+=("worker=$root")
      done <<<"$roots"
    fi
    ((${#add_args[@]} > 1)) || fail "the stack declares no package worker for compose::add to assemble"
  fi
  if ((${#add_args[@]} > 1)) || [[ -z "$project_template" ]]; then
    compose_trigger compose::add "${add_args[@]}" >"$artifact_dir/stack/add.json"
    await_compose_add "$artifact_dir/stack/add.json" "$artifact_dir/stack/add-operation.json"
  else
    jq -n '{status:"skipped",reason:"the runner is built from a commit and declared; compose::up starts the project"}' \
      >"$artifact_dir/stack/add.json"
  fi
fi
if [[ -n "$assemble_only" ]]; then
  # Ask on its own for whichever of those no graph brought.
  needed=("provider-$(jq -r '.suite.subject.provider' "$contract_path")")
  [[ "$profile_assets" != true ]] || needed+=(iii-directory)
  for worker in "${needed[@]}"; do
    if python3 "$contract_tool" roots --compose "$compose_file" | grep -q "^$worker@"; then
      continue
    fi
    compose_trigger compose::add "file=$compose_file" "worker=$worker" >"$artifact_dir/stack/add-$worker.json"
    await_compose_add "$artifact_dir/stack/add-$worker.json" "$artifact_dir/stack/add-$worker-operation.json"
  done
  python3 "$contract_tool" locked-workers --lock "${compose_file%.yaml}.lock" \
    >"$artifact_dir/stack/declared-workers.json"
  if (( ${kits_requested:-0} > 0 )); then
    python3 "$contract_tool" configure-profile-root --compose "$compose_file" \
      --profile-root "$project_dir" --namespace "$namespace"
  fi
  if (( ${kits_requested:-0} == 0 )); then
    # compose::add expanded every root into its graph and wrote the lock beside
    # the file; the exit handler takes the project down.
    log "Assembled $compose_file and its worker-compose.lock"
    failure_phase=complete
    exit 0
  fi

  failure_phase=project_start
  # compose::add already started the Directory from its resolved graph. A
  # project-wide restart forgets the cached manifest and reloads the profile
  # roots above; a named restart or another compose::up keeps the old config.
  compose_trigger compose::restart "file=$compose_file" >"$artifact_dir/stack/profile-root-restart.json"
  cp "$artifact_dir/stack/profile-root-restart.json" "$artifact_dir/stack/up.json"
  jq -e '.status == "ok"' "$artifact_dir/stack/up.json" >/dev/null
  compose_trigger compose::status "file=$compose_file" >"$artifact_dir/stack/status.json"
  iii_trigger 30000 engine::workers::list --json '{}' >"$artifact_dir/stack/workers.json"
  capture_processes "$artifact_dir/stack/processes-during.json"

  failure_phase=profile_assets
  load_profile_assets

  failure_phase=kit_installation
  mkdir -p "$artifact_dir/stack/kits"
  cp "$compose_file" "$run_root/pre-kit-worker-compose.yaml"
  cp "${compose_file%.yaml}.lock" "$run_root/pre-kit-worker-compose.lock"
  while IFS= read -r kit; do
    if [[ $kit == path:* ]]; then
      python3 "$contract_tool" install-path-kit --project-root "$project_dir" --directory "${kit#path:}" \
        --compose-lock "${compose_file%.yaml}.lock"
      continue
    fi
    if [[ $kit == commit:* ]]; then
      spec=${kit#commit:}
      python3 "$contract_tool" install-path-kit --project-root "$project_dir" --requested "$kit" \
        --directory "$kit_source_root/${spec##*@}/${spec%@*}" --compose-lock "${compose_file%.yaml}.lock"
      continue
    fi
    receipt="$artifact_dir/stack/kits/$(printf '%s' "$kit" | sha256sum | cut -c1-16).json"
    request=$(jq -cn --arg kit "$kit" '{kit:$kit,apply:true}')
    project_trigger directory::download-kit "$request" 1200000 >"$receipt"
    status=$(jq -r '.status // empty' "$receipt")
    case "$status" in
      applied | up_to_date) ;;
      planned) fail "Kit $kit was not applied automatically: $(jq -r '.message // "review required"' "$receipt")" ;;
      *) fail "Kit $kit installation answered '${status:-no status}'" ;;
    esac
  done < <(jq -r '.runtime.kits.requested[]' "$contract_path")
  python3 "$contract_tool" assert-lock-preserves-workers \
    --before "$run_root/pre-kit-worker-compose.lock" --after "${compose_file%.yaml}.lock"
  failure_phase=agent_profile_resolution
  profile_ids=$(python3 "$contract_tool" kit-agent-ids --lock "$project_dir/kits.lock" \
    --selected "$(jq -r '.suite.agent_profile // empty' "$contract_path")")
  wait_for_profiles <<<"$profile_ids"
  python3 "$contract_tool" export-kit-assets --project-root "$project_dir" \
    --output-root "$artifact_dir/stack/kit-assets"
  # Profile roots belong to this preparation attempt. Groups inject their own
  # after restoring the same assets; do not put this temporary path in identity.
  python3 "$contract_tool" configure-profile-root --compose "$compose_file" \
    --profile-root "$project_dir" --namespace "$namespace" --clear
  log "Installed the stack kits and froze $compose_file with its worker-compose.lock"
  failure_phase=complete
  exit 0
fi

# Preparation, not a retry: compose::add writes the graph's workers without
# their vault settings. When it brought the router, the judge or the vault,
# they get their `secret://` references and key file now; when it wrote the
# runner's browser, its prompt guidance is turned off. Either restarts the
# project once (only a project-wide restart reloads the manifest); otherwise
# nothing changes.
scoped=$(python3 "$contract_tool" scope-credentials --contract "$contract_path" \
  --compose "$compose_file" --env-file "$env_file")
if [[ -n "$scoped" ]]; then
  log "Scoped credentials and settings for the workers compose::add wrote: $(paste -sd' ' - <<<"$scoped")"
  compose_trigger compose::restart "file=$compose_file" >"$artifact_dir/stack/credentials-restart.json"
  jq -e '.status == "ok"' "$artifact_dir/stack/credentials-restart.json" >/dev/null
fi
python3 "$contract_tool" locked-workers --lock "${compose_file%.yaml}.lock" \
  >"$artifact_dir/stack/declared-workers.json"
export_compose

failure_phase=project_start
up_request=$(jq -cn --arg file "$compose_file" --argjson frozen "$frozen" '{file:$file,frozen:$frozen}')
start_compose "$up_request"
jq -e '.status == "ok"' "$artifact_dir/stack/up.json" >/dev/null
# Group stack is now up; the remaining work records and runs it.
compose_trigger compose::status "file=$compose_file" >"$artifact_dir/stack/status.json"
iii_trigger 30000 engine::workers::list --json '{}' >"$artifact_dir/stack/workers.json"
capture_processes "$artifact_dir/stack/processes-during.json"

# The confined shell writes this once the kernel refuses it the denied
# directories: without it, ide started some other way and reads everything.
if [[ -n "$subject_confinement" ]]; then
  failure_phase=subject_confinement
  jq -e --arg mode "$subject_confinement" '.mode == $mode' "$artifact_dir/stack/subject-confinement.json" >/dev/null \
    || fail "the subject's shell did not start confined; see logs/compose.log"
fi

# The keys go into the stack's own vault: the secrets worker re-reads each
# from the staging file itself, so no value is on a command line, and only a
# worker under the name of the container that references it may resolve it
# (a name the caller declares itself; README). Then no file holds a key.
failure_phase=credentials
grants=$(python3 "$contract_tool" vault-grants --contract "$contract_path" --compose "$compose_file" \
  --env-file "$env_file") \
  || fail "${grants#error: }"
if [[ -n "$grants" ]]; then
  vault_deadline=$((SECONDS + vault_wait_seconds))
  until vault_status=$(project_trigger secrets::status '{}' "$probe_ms" 2>/dev/null); do
    ((SECONDS < vault_deadline)) || fail "the secrets worker did not register within ${vault_wait_seconds}s"
    sleep 0.5
  done
  # From secrets 0.2.7 an import takes the manager token, the content of the
  # file the status names; an older worker names none and takes none. The CLI
  # puts the entry of III_CALL_DEFAULTS under the request, so the token is on
  # no command line. An iii CLI older than 0.27.0 ignores the variable, and
  # that worker then refuses the import.
  manager_token_file=$(jq -r '.manager.token_file // empty' <<<"$vault_status")
  import_defaults=
  if [[ -n "$manager_token_file" ]]; then
    import_defaults=$(jq -cn --rawfile token "$manager_token_file" --arg namespace "$namespace" \
      '{($namespace): {"secrets::import": {manager_token: ($token | rtrimstr("\n"))}}}') \
      || fail "the secrets manager token could not be read from $manager_token_file"
  fi
  while IFS= read -r grant; do
    III_CALL_DEFAULTS=$import_defaults project_trigger secrets::import "$grant" 30000 | jq -c '{name, ref, consumers}' >>"$artifact_dir/stack/vault.jsonl"
  done <<<"$grants"
fi
rm -f -- "$env_file"
if [[ -n "$grants" ]]; then
  await_vault "$grants"
fi

if [[ "$profile_assets" == true ]] && (( ${kits_requested:-0} == 0 )); then
  failure_phase=profile_assets
  load_profile_assets
fi

# The suite's profile and the profiles its generated tests (specs) run as.
spec_profiles=$(jq -r '[.suite.agent_profile, (.suite.specs // [])[].agent]
  | map(select(. != null)) | unique[]' "$contract_path")
if [[ -n "$spec_profiles" ]]; then
  failure_phase=agent_profile_resolution
  wait_for_profiles <<<"$spec_profiles"
fi

failure_phase=runner_readiness
# A catalog of the generated tests this suite states, so the run contract
# names the cases that will run.
catalog_payload=$(jq -c --argjson seed "$seed" \
  '{seed:$seed} + (if ((.suite.specs // []) | length) > 0 then {specs:.suite.specs} else {} end)' \
  "$contract_path")
runner_ready=false
readiness_started=$SECONDS
while ((SECONDS - readiness_started < wait_seconds)); do
  kill -0 "$engine_pid" 2>/dev/null || fail "iii engine exited before the E2E runner became ready"
  kill -0 "$compose_pid" 2>/dev/null || fail "iii compose exited before the E2E runner became ready"
  if project_trigger e2e::scenarios-list "$catalog_payload" "$probe_ms" \
    >"$artifact_dir/catalog.json" 2>"$artifact_dir/logs/runner-readiness.log"; then
    runner_ready=true
    break
  fi
  sleep 1
done
[[ "$runner_ready" == true ]] || fail "E2E runner did not register e2e::scenarios-list within \
${wait_seconds}s (gave up after $((SECONDS - readiness_started))s)"

failure_phase=materialization
python3 "$contract_tool" materialize \
  --contract "$contract_path" \
  --catalog "$artifact_dir/catalog.json" \
  --workers "$artifact_dir/stack/workers.json" \
  --namespace "$namespace" \
  --output "$artifact_dir/run-request.json" \
  --group-id "$campaign_group_id"

# Before the subject exists, as its user: no environment, command line or
# file under the run's roots may still hold a received value. A check for
# readable copies only: the stack's own functions still hand a key to a
# subject that asks for one on purpose (README, Run in Docker).
failure_phase=credentials
python3 "$contract_tool" check-readable-copies --root "$run_root" --root "$artifact_dir" \
  --accept "$run_root/secrets/login" --output "$artifact_dir/stack/readable-copies.json" \
  || fail "a credential the group received is readable by the subject's user; see stack/readable-copies.json"
rm -f -- "$HARNESS_E2E_CREDENTIALS_FILE"

failure_phase=execution
run_started=true
project_trigger e2e::run "$(jq -c . "$artifact_dir/run-request.json")" "$((admission_timeout_seconds * 1000))" \
  >"$artifact_dir/accepted.json"
remote_execution_id=$(jq -er '.execution_id | select(type == "string" and length > 0)' "$artifact_dir/accepted.json")
printf '%s\n' "$remote_execution_id" >"$artifact_dir/remote-execution-id.txt"

started_at=$SECONDS
poll_index=0
while true; do
  project_trigger e2e::status \
    "$(jq -cn --arg execution_id "$remote_execution_id" '{execution_id:$execution_id}')" 60000 \
    >"$artifact_dir/status.json"
  jq -e --arg id "$remote_execution_id" '.execution_id == $id' "$artifact_dir/status.json" >/dev/null
  [[ "$(jq -r '.terminal // false' "$artifact_dir/status.json")" == true ]] && break
  if ((SECONDS - started_at >= run_timeout_seconds)); then
    fail "E2E execution exceeded ${run_timeout_seconds}s"
  fi
  case "$poll_index" in 0) delay=2 ;; 1) delay=5 ;; 2) delay=10 ;; *) delay=30 ;; esac
  poll_index=$((poll_index + 1))
  sleep "$delay"
done

terminal_phase=$(jq -r '.phase' "$artifact_dir/status.json")
terminal_failure=""
if [[ "$terminal_phase" != completed ]]; then
  terminal_failure=$(jq -r '.error // empty' "$artifact_dir/status.json")
  [[ -n "$terminal_failure" ]] || terminal_failure="E2E execution ended in $terminal_phase"
fi

failure_phase=results
results_response="$artifact_dir/results-get.json"
project_trigger e2e::results-get \
  "$(jq -cn --arg execution_id "$remote_execution_id" '{execution_id:$execution_id}')" 120000 \
  >"$results_response"
jq -e --arg id "$remote_execution_id" '.execution_id == $id' "$results_response" >/dev/null
native_result_path=$(jq -r '.result_path | select(type == "string" and length > 0)' "$results_response")
[[ -n "$native_result_path" ]] || fail "${terminal_failure:-E2E execution produced no result artifact}"
case "$native_result_path" in
  /*|*".."*) fail "unsafe native result path: $native_result_path" ;;
esac
native_dir="$e2e_data/$(dirname -- "$native_result_path")"
for native_name in results.json manifest.json observation.json; do
  test -f "$native_dir/$native_name"
  cp -- "$native_dir/$native_name" "$artifact_dir/$native_name"
done
python3 "$repo_root/scripts/extract_kanban_reports.py" \
  --native-dir "$native_dir" --output-dir "$artifact_dir/deliverables" \
  >"$artifact_dir/kanban-deliverables.json"
expected_results_sha=$(jq -er '.observation.evidence.results_sha256' "$results_response")
expected_manifest_sha=$(jq -er '.observation.evidence.manifest_sha256' "$results_response")
observed_results_sha="sha256:$(sha256sum "$artifact_dir/results.json" | cut -d ' ' -f1)"
observed_manifest_sha="sha256:$(sha256sum "$artifact_dir/manifest.json" | cut -d ' ' -f1)"
[[ "$observed_results_sha" == "$expected_results_sha" ]]
[[ "$observed_manifest_sha" == "$expected_manifest_sha" ]]

if project_trigger e2e::archive \
  "$(jq -cn --arg execution_id "$remote_execution_id" '{execution_id:$execution_id,retention_class:"longitudinal"}')" 120000 \
  >"$artifact_dir/archive.json" 2>"$artifact_dir/logs/archive.log"; then
  project_trigger e2e::archive-head \
    "$(jq -cn --arg execution_id "$remote_execution_id" '{execution_id:$execution_id}')" 120000 \
    >"$artifact_dir/archive-head.json" 2>>"$artifact_dir/logs/archive.log" || true
fi
# Archiving is best effort: whatever it answered is not why the group failed.
rm -f "$iii_failed"
[[ -z "$terminal_failure" ]] || fail "$terminal_failure"

failure_phase=compose_down
compose_trigger compose::down "file=$compose_file" >"$artifact_dir/stack/down.json"
compose_down=true
failure_phase=complete
