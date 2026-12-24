#!/usr/bin/env bash
# Run one phase of an execution in the executor image.
#
#   scripts/run_in_image.sh [--env-file FILE] prepare [resolve|build|materialize|preflight|assemble|fixtures]
#   scripts/run_in_image.sh [--env-file FILE] group
#   scripts/run_in_image.sh [--env-file FILE] finalize
#   scripts/run_in_image.sh image    print the image this checkout runs in
#
# The image holds only tools (the Dockerfile beside scripts/). The scripts are
# this checkout's: its root is mounted read-only at the same path (for a group,
# only the parts its scripts and its case's runner read), and only the
# target/ directory, where every phase writes, read-write (for a group, a
# target/ of its own: the contract, the stack's template and its case's
# fixtures, read-only but for the Kanban checkout, and its artifacts). What a pinned
# commit's build, the stack's runner or a group's subject writes stays below
# target/; the scripts the host runs afterwards are out of its reach (short of
# the root a group's user can reach, below). No container can gain privileges,
# each has a network of its own (a group starts its engine on 49134 there),
# and every phase runs as the calling user. Nothing reaches the host's
# Docker: a `group` container is privileged and starts as root, with a volume
# at /var/lib/docker, for the Docker daemon scripts/executor.sh starts in it
# before it runs the group as the calling user. The containers its scenarios
# start are that daemon's and go with the group's container and its volume.
# Its user reaches root in that container through the daemon's socket, and
# a privileged container is root on the host: what the host's socket gave a
# group before, and no more. The group case-lookout-build alone has no
# privilege and no Docker daemon: its test's answer key is on the host, out
# of its subject's reach. It starts as root all the same and runs as the
# calling user: root's processes hold the credentials the container received
# in their environment, where the group's user cannot read them.
#
# The environment the phases read passes through by name, never by value on
# the command line: HARNESS_E2E_*, DISPATCH_*, the git configuration that
# GIT_CONFIG_COUNT states, CI, the execution key, the provider credentials,
# to `prepare resolve` and `prepare fixtures` alone, GITHUB_TOKEN, and to
# `prepare resolve` alone FIXTURE_TOKEN (the private fixture's head);
# --env-file adds a file of them. `prepare` without a step runs resolve,
# build, materialize and assemble, each in a container of its own, the env
# file only for assemble: the commits a stack pins are built with neither.
# `prepare build` alone also sees the build cache HARNESS_E2E_WORKER_BUILDS
# names.
# The phase learns which variables are credentials from
# HARNESS_E2E_CREDENTIALS, the names of that file: the launcher hands those to
# the stack's secrets vault through a staging file it deletes once the vault
# holds them, the runner gets the names only, and packaging redacts their
# values out of evidence.
#
# The container is labelled harness-e2e.execution=$EXECUTION_KEY,
# harness-e2e.phase and harness-e2e.group. Interrupted, the wrapper stops it.
set -Eeuo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
repository=ghcr.io/iii-hq/harness-e2e
image="$repository:tools-$(sha256sum "$root/Dockerfile" | cut -c1-12)"

env_file=""
if [[ "${1:-}" == --env-file ]]; then
  env_file=${2:?--env-file needs a file}
  shift 2
fi
phase=${1:?usage: run_in_image.sh [--env-file FILE] prepare|group|finalize [args...] | image}
shift
if [[ "$phase" == image ]]; then
  printf '%s\n' "$image"
  exit 0
fi

warn() { printf '::warning::%s\n' "$*" >&2; }

if [[ "$phase" == prepare && $# -eq 0 ]]; then
  for step in resolve build materialize assemble; do
    if [[ "$step" == assemble && -n "$env_file" ]]; then
      bash "${BASH_SOURCE[0]}" --env-file "$env_file" prepare "$step" || exit
    else
      bash "${BASH_SOURCE[0]}" prepare "$step" || exit
    fi
  done
  exit 0
fi

# A preparation step keeps what it prints on stderr in
# target/harness-e2e-prepare/STEP.log and, when it fails, names itself in
# target/harness-e2e-prepare/failed: the workflow tells Release Control why
# preparation failed from the error iii printed there.
step=${1:-}
prepared=$root/target/harness-e2e-prepare
cidfile=""
finish() {
  local status=$?
  [[ -z "$cidfile" ]] || rm -f "$cidfile"
  [[ "$phase" != prepare ]] || ((status == 0)) || printf '%s\n' "$step" >"$prepared/failed"
}
trap finish EXIT
if [[ "$phase" == prepare ]]; then
  mkdir -p "$prepared"
  rm -f "$prepared/failed"
  exec 2> >(tee "$prepared/$step.log" >&2)
fi

# A group that fails before its container ran leaves its failure where the
# launcher would have, so it reports an infrastructure failure, not nothing.
record_failure() {
  local artifacts=${HARNESS_E2E_ARTIFACTS_DIR:-} error=${3//\\/\\\\}
  [[ -n "$artifacts" && ! -e "$artifacts/failure.json" ]] || return 0
  mkdir -p "$artifacts"
  printf '{"phase":"%s","outcome":"infra_failed","error":"%s","exit_code":%d}\n' \
    "$1" "${error//\"/\\\"}" "$2" >"$artifacts/failure.json"
}

# The published image, else one this host built before, else build it now: a
# Dockerfile nobody has published yet (a branch that changed it) still runs.
# The execution records the registry's digest when the image came from it,
# else the tag alone.
reference=$image
if docker pull --quiet "$image" >/dev/null 2>&1; then
  reference=$(docker image inspect --format '{{range .RepoDigests}}{{println .}}{{end}}' "$image" \
    | grep -m1 "^$repository@" || printf '%s' "$image")
elif docker image inspect "$image" >/dev/null 2>&1; then
  warn "$image is not published; running the one this host built"
else
  warn "$image is not published; building it from $root/Dockerfile"
  docker build --tag "$image" - <"$root/Dockerfile" >&2 || {
    status=$?
    record_failure executor_image "$status" "could not pull or build $image"
    exit "$status"
  }
fi

cidfile=$(mktemp -u "${TMPDIR:-/tmp}/harness-e2e-executor.XXXXXX.cid")

labels=(--label "harness-e2e.execution=${EXECUTION_KEY:-}" --label "harness-e2e.phase=$phase"
  --label "harness-e2e.group=${HARNESS_E2E_CAMPAIGN_GROUP_ID:-}")
mkdir -p "$root/target"
mounts=(--volume "$root:$root:ro" --volume "$root/target:$root/target")
if [[ "$phase" == group ]]; then
  # A group's subject has a shell: it sees what the group's scripts and its
  # case's released runner read from disk, never the evaluator's source,
  # fixtures or expected outputs (src/, the rest of tests/, docs/). Of
  # target/, which one checkout's groups share where it runs them all (the
  # Console's Docker executions), it sees the contract, the stack's template
  # and its own case's fixtures, read-only, and its own artifacts: not another
  # group's evidence, an earlier attempt or another test's fixture, and not
  # the runner the groups after it start to rewrite it (short of the root its
  # daemon gives it, above). HARNESS_E2E_SUBJECT_CONFINEMENT=landlock closes
  # all of this checkout to its shell as well (scripts/confine_subject.py).
  readable=(scripts config stacks schemas target/harness-e2e-contract target/execution-template)
  writable=""
  # By group id, which names only a group's first case: a test fails if any
  # case below is grouped (no_case_whose_fixture_is_mounted_by_group_id_is_grouped).
  # The target/ checkouts are the ones scripts/executor.sh routes that group to.
  case "${HARNESS_E2E_CAMPAIGN_GROUP_ID:-}" in
    # The bootstrap installs the fixture's node_modules in its checkout, which
    # every Kanban group of the checkout shares, writable.
    case-kanban-*) readable+=(src/scenarios/kanban/catalog.json) writable=target/kanban-fixture ;;
    case-chess-engine-build) readable+=(tests/fixtures/chess-worker) ;;
    case-form-flow-build | case-state-machine-canvas-build) readable+=(tests/fixtures/visual-worker) ;;
    case-release-train-recovery) readable+=(fixtures/release_train_recovery) ;;
    case-cross-repo-contract-migration) readable+=(fixtures/cross_repo_contract_migration) ;;
    case-registry-verification) readable+=(target/registry-sources/registry target/registry-verification-fixture) ;;
    case-registry-*) readable+=(target/registry-sources/registry target/registry-sources/e2e-fixture) ;;
    case-trending-topics-build) readable+=(target/trending-topics-fixture) ;;
    # What the host's grader writes for the runner to read.
    case-lookout-build) readable+=(target/lookout-result) ;;
  esac
  # Artifacts lose the executable bit on their way to a group job; the
  # workers built from a commit get it back here, read-only as the group has them.
  # Whether a path is where its name says. The host resolves what it binds
  # and what it changes: through a link a build left below target/, that
  # would be a directory outside the checkout.
  in_place() { [[ -e "$1" && ! -L "$1" && "$(cd "${1%/*}" && pwd -P)/${1##*/}" == "$1" ]]; }
  # Files only, for the same reason.
  ! in_place "$root/target/harness-e2e-contract/workers" ||
    find "$root/target/harness-e2e-contract/workers" -path '*/bin/*' -type f \
      -exec chmod a+x {} + 2>/dev/null || true
  # Whatever else a group writes below target/ goes with its container: in
  # memory, so no more than a stray file's worth. Quoted for a comma in the path.
  mounts=(--mount "type=tmpfs,\"dst=$root/target\",tmpfs-size=67108864")
  for path in "${readable[@]}" ${writable:+"$writable"}; do
    in_place "$root/$path" || continue
    [[ "$path" == "$writable" ]] && mode="" || mode=:ro
    mounts+=(--volume "$root/$path:$root/$path$mode")
  done
  # Its artifacts, made and bound where their name says, below target/, or
  # the group does not start: the launcher refuses any other, and left
  # unbound its evidence would go with the container.
  artifacts=${HARNESS_E2E_ARTIFACTS_DIR:-$root/target/harness-e2e-shadow}
  [[ "$artifacts" == /* ]] || artifacts=$root/$artifacts
  artifacts=${artifacts%/}
  own_artifacts() {
    [[ "$artifacts" == "$root"/target/?* && "/$artifacts/" != */../* ]] || return
    local parent=$artifacts
    until [[ -e "$parent" ]]; do parent=${parent%/*}; done
    in_place "$parent" && mkdir -p "$artifacts"
  }
  if ! own_artifacts; then
    echo "the artifacts directory $artifacts is not a directory of its own below $root/target" >&2
    exit 2
  fi
  mounts+=(--volume "$artifacts:$artifacts")
fi
args=(run --rm --init --cidfile "$cidfile" "${labels[@]}"
  --security-opt no-new-privileges
  "${mounts[@]}" --workdir "$root"
  --env "HARNESS_E2E_EXECUTOR_IMAGE=$reference")
if [[ "$phase" == group ]]; then
  args+=(--user 0:0 --env "HARNESS_E2E_EXECUTOR_USER=$(id -u):$(id -g)")
  if [[ "${HARNESS_E2E_CAMPAIGN_GROUP_ID:-}" != case-lookout-build ]]; then
    # Anonymous, so --rm removes it; labelled like the container.
    volume=type=volume,dst=/var/lib/docker
    for label in "${labels[@]}"; do
      [[ "$label" == --label ]] || volume+=",volume-label=$label"
    done
    # A cgroup namespace of its own whatever the host's default: the daemon
    # rearranges the cgroups it sees.
    args+=(--privileged --cgroupns private --mount "$volume")
  fi
else
  args+=(--user "$(id -u):$(id -g)")
fi
credentials=()
# A build runs the commits a stack pins: no credentials reach it.
building=false
[[ "$phase" != prepare || "${1:-}" != build ]] || building=true
[[ -z "$env_file" || "$building" == false ]] || warn "prepare build takes no credentials; ignoring --env-file $env_file"
if [[ -n "$env_file" && "$building" == false ]]; then
  args+=(--env-file "$env_file")
  # Names only, as Docker reads the file; Docker refuses a file it cannot.
  if [[ -r "$env_file" ]]; then
    while IFS= read -r line || [[ -n "$line" ]]; do
      line=${line#"${line%%[![:space:]]*}"}
      if [[ "$line" == *=* && "${line%%=*}" =~ ^[A-Z][A-Z0-9_]*$ ]]; then
        credentials+=("${line%%=*}")
      fi
    done <"$env_file"
  fi
fi
((${#credentials[@]} == 0)) || args+=(--env "HARNESS_E2E_CREDENTIALS=${credentials[*]}")
# A build cache outside the checkout, at the same path: the Console's Docker
# executions keep the workers built from a commit under its data directory.
if [[ "$phase" == prepare && "${1:-}" == build && -n "${HARNESS_E2E_WORKER_BUILDS:-}" ]]; then
  mkdir -p "$HARNESS_E2E_WORKER_BUILDS"
  args+=(--volume "$HARNESS_E2E_WORKER_BUILDS:$HARNESS_E2E_WORKER_BUILDS")
fi
for name in $(compgen -e); do
  case "$name" in
    HARNESS_E2E_EXECUTOR_IMAGE | HARNESS_E2E_EXECUTOR_USER | HARNESS_E2E_CREDENTIALS) ;;
    # Only resolving a dispatch and fetching fixtures call GitHub; a group's
    # subject has a shell, and a build runs a commit's code.
    GITHUB_TOKEN) [[ "$phase" != prepare || ! "${1:-}" =~ ^(resolve|fixtures)$ ]] || args+=(--env "$name") ;;
    FIXTURE_TOKEN) [[ "$phase" != prepare || "${1:-}" != resolve ]] || args+=(--env "$name") ;;
    DEEPSEEK_API_KEY | ZAI_API_KEY | TYPESAFE_API_KEY) [[ "$building" == true ]] || args+=(--env "$name") ;;
    # What a subscription login holds besides its access token (which comes
    # in the env file): no secret, and for a group alone.
    CODEX_ACCOUNT_ID | CLAUDE_CODE_EXPIRES_AT) [[ "$phase" != group ]] || args+=(--env "$name") ;;
    HARNESS_E2E_* | DISPATCH_* | GIT_CONFIG_COUNT | GIT_CONFIG_KEY_* | GIT_CONFIG_VALUE_* | CI | EXECUTION_KEY | \
      RELEASE_CONTROL_OIDC_AUDIENCE)
      args+=(--env "$name") ;;
  esac
done

# In the background, so a signal reaches the trap now rather than when the
# container ends: an interrupted phase stops its container (whose launcher
# still takes its stack down) instead of leaving it writing evidence.
docker "${args[@]}" "$image" bash scripts/executor.sh "$phase" "$@" &
container=$!
stop() {
  trap - INT TERM
  [[ ! -s "$cidfile" ]] || docker stop --time 30 "$(<"$cidfile")" >/dev/null 2>&1 || true
  wait "$container" 2>/dev/null || true
  exit "$1"
}
trap 'stop 130' INT
trap 'stop 143' TERM
status=0
wait "$container" || status=$?
if ((status != 0)) && [[ ! -s "$cidfile" ]]; then
  record_failure executor_start "$status" "the executor container did not start"
elif ((status != 0)) && [[ "$phase" == group ]]; then
  # Before the launcher ran (its Docker daemon did not start, say) or
  # without it writing one.
  record_failure executor "$status" "the group's executor container exited $status before the group recorded a failure"
fi
exit "$status"
