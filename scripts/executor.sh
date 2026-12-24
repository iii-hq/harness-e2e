#!/usr/bin/env bash
# One phase of an execution, run from the checkout's root inside the executor
# image (scripts/run_in_image.sh starts it there). Every phase reads and writes
# below target/, as the workflow always has; GitHub's jobs and the Console's
# Docker executions run the same phases:
#
#   prepare resolve|build|materialize|preflight|assemble|fixtures
#       resolve      read the dispatch (DISPATCH_*), resolve iii, the template,
#                    every `commit:` the stack pins and the head of each
#                    fixture repository that follows its branch, with
#                    GITHUB_TOKEN when there is one (and FIXTURE_TOKEN for
#                    the private fixture).
#       build        build what the stack pins to a commit into the contract,
#                    through the build cache HARNESS_E2E_WORKER_BUILDS
#                    (default target/worker-builds). It runs the commits'
#                    code: never with a token or credentials, and on its own,
#                    so what else the execution runs cannot reach the cache.
#       materialize  fetch the stack's runner and materialize the suite with it,
#                    cut down to the slots DISPATCH_SLOTS named, if any.
#       preflight    check that the model's provider takes its key, the Kanban
#                    fixture's catalog reads and the Registry answers, asking
#                    again for a few minutes (scripts/preflight.py).
#       assemble     write one contract per campaign (EXECUTION_KEY), assemble
#                    and lock the stack once, and lock every contract to it.
#       fixtures     check out below target/ what the groups start from and
#                    no package brings: the Kanban fixture, the stack's
#                    template, the Registry sources and the trending topics
#                    fixture, each at the commit resolve resolved, so every
#                    group starts from the same one. For the group
#                    HARNESS_E2E_CAMPAIGN_GROUP_ID names, else for every group
#                    of the execution. The private ones read GITHUB_TOKEN.
#       In that order; scripts/run_in_image.sh runs each in a container of
#       its own. GitHub restores and saves the build cache around build and
#       reports the materialized suite to Release Control before anything is
#       assembled.
#   group     start one group's frozen stack and run its scenarios
#             (HARNESS_E2E_CONTRACT, HARNESS_E2E_CAMPAIGN_GROUP_ID, ...), with
#             the fixture repositories it clones read from those checkouts.
#             Started as root with HARNESS_E2E_EXECUTOR_USER=UID:GID (as
#             run_in_image.sh does, privileged), it first starts a Docker
#             daemon of its own, with the pull-through caches
#             HARNESS_E2E_REGISTRY_MIRRORS names, and runs the group as that
#             user. The group case-lookout-build, which has no privilege,
#             runs as that user with no daemon.
#   package WORKFLOW ROOT...
#             check that each ROOT (below target/, its contract in
#             stack-lock.json) holds nothing unsafe and hash it into its
#             bundle-manifest.json; WORKFLOW is the JSON naming who ran it.
#   finalize [restore|aggregate]
#       restore    lay every campaign's groups out under
#                  target/harness-e2e-campaign/ from the group bundles
#                  target/selected-group-artifacts.json names in
#                  ${HARNESS_E2E_GROUP_ARTIFACTS:-target/downloaded-groups};
#                  a group no bundle was selected for reads as never
#                  observed; a selected bundle that is not there fails the
#                  restore.
#       aggregate  aggregate every campaign there with the stack's runner
#                  into its execution-summary.json.
#       Without an argument, both.
set -Eeuo pipefail

# iii telemetry stays off in every phase and in all it starts, whatever an
# --env-file (a provider_env_file overrides the image's ENV) says; the workers
# Compose adds to the graph inherit it from the engine and daemon.
export III_TELEMETRY_ENABLED=false

usage() {
  echo "usage: executor.sh prepare resolve|build|materialize|preflight|assemble|fixtures | group | package WORKFLOW ROOT... | finalize [restore|aggregate]" >&2
  exit 2
}

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
contract_dir=target/harness-e2e-contract
contracts=$contract_dir/contracts

# The container runs as the caller's uid (a group, as the uid it names),
# which the image may not know; git, Node and Python ask the passwd database
# who that is.
user=${HARNESS_E2E_EXECUTOR_USER:-$(id -u):$(id -g)}
if ! getent passwd "${user%:*}" >/dev/null && [[ -w /etc/passwd ]]; then
  printf 'executor:x:%s:%s::%s:/bin/bash\n' "${user%:*}" "${user#*:}" "$HOME" >>/etc/passwd
fi

resolve() {
  python3 scripts/prepare_execution.py dispatch --contract-dir "$contract_dir"
  python3 scripts/prepare_execution.py runtime --contract-dir "$contract_dir"
}

build() {
  python3 scripts/prepare_execution.py commits --contract-dir "$contract_dir" \
    --cache-dir "${HARNESS_E2E_WORKER_BUILDS:-target/worker-builds}"
}

materialize() {
  # The suite is materialized by the runner the stack runs, never by a build
  # of this checkout: its master plan and scenario catalog are the ones every
  # group executes. suite.json is the snapshot; profile.json is the same file
  # under the name older Console imports and the ledger reports read.
  # `--profile` is the flag every runner release knows.
  local runner suite
  runner=$(python3 scripts/prepare_execution.py runner --contract-dir "$contract_dir" --work-dir "$(mktemp -d)")
  suite=$(jq -r '.suite | if type == "string" then . else tojson end' "$contract_dir/execution.json")
  "$runner" test-plan materialize --profile "$suite" >"$contract_dir/suite.json"
  python3 scripts/prepare_execution.py slots --contract-dir "$contract_dir"
  jq -e '.campaigns | length > 0' "$contract_dir/suite.json" >/dev/null
  # A suite selected by tag names every tag no selected test protects.
  jq -r '.impact.uncovered[]? | "::warning title=Uncovered tag::No selected test protects \(.dimension) \(.name): \(.reason)"' \
    "$contract_dir/suite.json" >&2
  cp "$contract_dir/suite.json" "$contract_dir/profile.json"
}

preflight() {
  python3 scripts/preflight.py --contract-dir "$contract_dir"
}

assemble() {
  python3 scripts/prepare_execution.py contracts \
    --contract-dir "$contract_dir" \
    --execution-key "${EXECUTION_KEY:?EXECUTION_KEY names the execution}" \
    --oidc-audience "${RELEASE_CONTROL_OIDC_AUDIENCE:-release-control-harness-e2e}"
  # Once for the whole execution: compose::add expands every declared worker
  # into its graph and writes worker-compose.lock. The groups start exactly
  # that project, frozen, so they all run the same versions. It gets the
  # credentials the groups get, and one more try before the execution fails.
  HARNESS_E2E_CONTRACT="$contracts/$(jq -r '.campaign_ids[0]' "$contracts/resolution.json").json"
  HARNESS_E2E_CAMPAIGN_GROUP_ID=$(jq -r '.matrix.include[0].group_id' "$contracts/resolution.json")
  export HARNESS_E2E_CONTRACT HARNESS_E2E_CAMPAIGN_GROUP_ID HARNESS_E2E_ASSEMBLE_ONLY=1
  # Kit planning must see the template's files so native collision handling
  # can either apply cleanly or fail preparation with its review plan.
  local template_revision
  template_revision=""
  if jq -e '.runtime.kits.requested | length > 0' "$HARNESS_E2E_CONTRACT" >/dev/null; then
    template_revision=$(jq -r '.template.revision // empty' "$contracts/resolution.json")
  fi
  [[ -z "$template_revision" ]] || checkout iii-hq/templates "$template_revision" target/execution-template
  local attempt assembled=""
  for attempt in 1 2; do
    export HARNESS_E2E_ARTIFACTS_DIR="$PWD/target/harness-e2e-assembly/attempt-$attempt"
    if bash scripts/run_exact_stack_group.sh; then
      assembled=$HARNESS_E2E_ARTIFACTS_DIR/stack
      break
    fi
    echo "::warning::stack assembly attempt $attempt failed"
  done
  [[ -n "$assembled" ]] || { echo "the stack could not be assembled" >&2; return 1; }
  python3 scripts/prepare_execution.py lock --contract-dir "$contract_dir" --assembled "$assembled"
  # A missing or empty matrix means no group runs: say so here.
  jq -e '.matrix.include | length > 0' "$contracts/resolution.json" >/dev/null
  local contract
  for contract in "$contracts"/*.json; do
    [[ "$(basename "$contract")" == resolution.json ]] && continue
    python3 scripts/exact_stack_campaign.py validate --contract "$contract" >/dev/null
  done
}

# The revisions the scenarios expect of their fixture sources.
REGISTRY_REVISION=662eb87c1bdbb395f36264d5d26bf823e2ace783
# registry_verification's delivery: VERIFICATION_FIXTURE_SHA in src/scenarios/registry.rs.
REGISTRY_VERIFICATION_REVISION=0d7c5088e1a5f38684acf0630cd57bcfb656433c
TRENDING_TOPICS_REVISION=3ee24f7ace3c014db35423f14939ad3f6ce0c3d2
PRIVATE_REPOSITORIES=" iii-hq/registry iii-hq/e2e-fixture "

# checkout REPOSITORY REF DIRECTORY [full]: REF is a commit, a branch, or
# empty for the default branch, one commit deep unless `full`. A directory
# that already holds that commit is kept. The token of a private repository
# goes in the environment of the git calls, never on disk or a command line.
checkout() {
  local repository=$1 ref=$2 directory=$3 depth=(--depth 1) try
  [[ "${4:-}" != full ]] || depth=()
  if [[ -d "$directory/.git" && "$ref" =~ ^[0-9a-f]{40}$ ]] \
    && [[ "$(git -C "$directory" rev-parse HEAD 2>/dev/null)" == "$ref" ]]; then
    return 0
  fi
  # Three tries, as actions/checkout makes: a passing 5xx must not cost a
  # group its fixture.
  for try in 1 2 3; do
    rm -rf "$directory"
    if (
      if [[ "$PRIVATE_REPOSITORIES" == *" $repository "* && -n "${GITHUB_TOKEN:-}" ]]; then
        export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=http.https://github.com/.extraheader
        GIT_CONFIG_VALUE_0="AUTHORIZATION: basic $(printf 'x-access-token:%s' "$GITHUB_TOKEN" | base64 -w0)"
        export GIT_CONFIG_VALUE_0
      fi
      url=https://github.com/$repository.git
      if [[ "$ref" =~ ^[0-9a-f]{40}$ ]]; then
        git init -q "$directory" \
          && git -C "$directory" fetch -q "${depth[@]}" "$url" "$ref" \
          && git -C "$directory" checkout -q --detach FETCH_HEAD
      else
        git clone -q "${depth[@]}" ${ref:+--branch "$ref"} "$url" "$directory"
      fi
    ); then
      return 0
    fi
    echo "::warning::checking out $repository failed (try $try of 3)" >&2
    ((try == 3)) || sleep "$((try * 5))"
  done
  return 1
}

fixtures() {
  local groups group template kanban fixture
  if [[ -n "${HARNESS_E2E_CAMPAIGN_GROUP_ID:-}" ]]; then
    groups=$HARNESS_E2E_CAMPAIGN_GROUP_ID
  else
    groups=$(jq -r '[.matrix.include[].group_id] | unique | .[]' "$contracts/resolution.json")
  fi
  # The heads of the fixture repositories that follow a branch, resolved once
  # for the execution. A head preparation could not resolve falls back to the
  # fixture's pin, or, without one, leaves the group on the branch, as
  # prepare_execution.py recorded in fixture_fallbacks.
  kanban=$(jq -r '.fixture_revisions["kanban-e2e-fixture"] // empty' "$contracts/resolution.json")
  fixture=$(jq -r '.fixture_revisions["e2e-fixture"] // empty' "$contracts/resolution.json")
  for group in $groups; do
    case "$group" in
      case-kanban-*)
        # Identity holds: never a branch head nobody named.
        checkout iii-hq/kanban-e2e-fixture "${kanban:?preparation named no kanban-e2e-fixture commit}" \
          target/kanban-fixture full
        # The bootstrap holds HEAD to main: main is the commit named.
        git -C target/kanban-fixture update-ref refs/heads/main HEAD
        ;;
      # Its own directory: an execution that prepares every group into one
      # target/ must not put the pinned delivery in the head's checkout.
      case-registry-verification)
        checkout iii-hq/registry "$REGISTRY_REVISION" target/registry-sources/registry
        # With its history: every rotation fast-forwards the delivery branch,
        # so a released runner still pinning an earlier delivery finds it here.
        checkout iii-hq/e2e-fixture "$REGISTRY_VERIFICATION_REVISION" target/registry-verification-fixture full
        ;;
      case-registry-*)
        checkout iii-hq/registry "$REGISTRY_REVISION" target/registry-sources/registry
        checkout iii-hq/e2e-fixture "$fixture" target/registry-sources/e2e-fixture
        ;;
      case-trending-topics-build)
        checkout iii-hq/e2e-fixture "$TRENDING_TOPICS_REVISION" target/trending-topics-fixture
        ;;
    esac
  done
  template=$(jq -r '.template.revision // empty' "$contracts/resolution.json")
  [[ -z "$template" ]] || checkout iii-hq/templates "$template" target/execution-template
}

# The fixture repositories a group's scenarios clone, read from the
# checkouts `prepare fixtures` left; git reads this from the environment. A
# checkout that is missing fails the clone, and the scenario says so.
route_fixtures() {
  local routes=()
  case "${HARNESS_E2E_CAMPAIGN_GROUP_ID:-}" in
    case-registry-verification)
      routes=(target/registry-sources/registry https://github.com/iii-hq/registry.git
        target/registry-verification-fixture https://github.com/iii-hq/e2e-fixture.git)
      ;;
    case-registry-*)
      routes=(target/registry-sources/registry https://github.com/iii-hq/registry.git
        target/registry-sources/e2e-fixture https://github.com/iii-hq/e2e-fixture.git)
      ;;
    case-trending-topics-build) routes=(target/trending-topics-fixture git@github.com:iii-hq/e2e-fixture.git) ;;
  esac
  local index
  for ((index = 0; index < ${#routes[@]} / 2; index++)); do
    export "GIT_CONFIG_KEY_$index=url.file://$PWD/${routes[index * 2]}.insteadOf"
    export "GIT_CONFIG_VALUE_$index=${routes[index * 2 + 1]}"
  done
  ((${#routes[@]} == 0)) || export GIT_CONFIG_COUNT=$((${#routes[@]} / 2))
}

# A group's own Docker daemon: every container a scenario starts is this
# container's (its network, so a port published on 127.0.0.1 is where the
# group looks for it; its data root, the /var/lib/docker volume) and dies
# with it. The group runs as the user, who reaches the daemon's socket
# through its group. That socket makes it root in this container, and this
# container is privileged: root-equivalent on the host, as the host's socket
# was before. Stopped, the daemon stops its containers.
group() {
  route_fixtures
  if [[ -z "${HARNESS_E2E_EXECUTOR_USER:-}" ]]; then
    exec bash scripts/run_exact_stack_group.sh
  fi
  # A confined subject (HARNESS_E2E_SUBJECT_CONFINEMENT) reads all of the temp
  # dir, so the launcher makes the group's runtime tree here instead: a
  # directory that root makes and only the group's user enters.
  if [[ -n "${HARNESS_E2E_SUBJECT_CONFINEMENT:-}" ]]; then
    export HARNESS_E2E_RUNTIME_PARENT=/var/lib/harness-e2e
    install -d -m 700 -o "${user%:*}" -g "${user#*:}" "$HARNESS_E2E_RUNTIME_PARENT"
  fi
  # No daemon where run_in_image.sh gave no privilege. Root started this
  # container only so that the environment it received, which init keeps,
  # is not the group's user's to read.
  if [[ "${HARNESS_E2E_CAMPAIGN_GROUP_ID:-}" == case-lookout-build ]]; then
    exec setpriv --reuid "${user%:*}" --regid "${user#*:}" --clear-groups \
      bash scripts/run_exact_stack_group.sh
  fi
  # cgroup v2: dockerd hands the controllers down only from a cgroup that
  # holds no process, so this container's move into a leaf first, as
  # Docker's own dind does (run_in_image.sh gives it a cgroup namespace).
  if [[ -w /sys/fs/cgroup/cgroup.subtree_control ]]; then
    mkdir -p /sys/fs/cgroup/init
    xargs -rn1 </sys/fs/cgroup/cgroup.procs >/sys/fs/cgroup/init/cgroup.procs 2>/dev/null || true
    sed -e 's/ / +/g' -e 's/^/+/' </sys/fs/cgroup/cgroup.controllers >/sys/fs/cgroup/cgroup.subtree_control
  fi
  # Pull-through caches by registry, "REGISTRY=URL ...": the daemon pulls
  # from the mirror first and from the registry when the mirror fails.
  local mirrors mirror registry server
  read -ra mirrors <<<"${HARNESS_E2E_REGISTRY_MIRRORS:-}"
  for mirror in "${mirrors[@]}"; do
    if [[ ! "$mirror" =~ ^[A-Za-z0-9][A-Za-z0-9.:-]*=https?://[^\"\\]+$ ]]; then
      echo "::warning::ignoring registry mirror '$mirror': not REGISTRY=http(s)://HOST[:PORT]" >&2
      continue
    fi
    registry=${mirror%%=*} server=${mirror%%=*}
    [[ "$registry" != docker.io ]] || server=registry-1.docker.io
    mkdir -p "/etc/docker/certs.d/$registry"
    printf 'server = "https://%s"\n[host."%s"]\n  capabilities = ["pull", "resolve"]\n' \
      "$server" "${mirror#*=}" >"/etc/docker/certs.d/$registry/hosts.toml"
  done
  # A command bash starts in the background ignores SIGINT and SIGQUIT; the
  # daemon and the group get them back, as they have them on a runner.
  local log=${TMPDIR:-/tmp}/dockerd.log try status=0
  env --default-signal=INT,QUIT dockerd --group "${user#*:}" >"$log" 2>&1 &
  daemon=$!
  for ((try = 0; try < 60; try++)); do
    docker version >/dev/null 2>&1 && break
    kill -0 "$daemon" 2>/dev/null || try=60
    sleep 1
  done
  if ((try >= 60)); then
    tail -n 50 "$log" >&2
    echo "the group's Docker daemon did not start" >&2
    stop_daemon
    return 1
  fi
  # A worker that boots a VM needs KVM: the group runs in the device's group.
  local groups=(--clear-groups)
  if [[ -c /dev/kvm ]]; then
    groups=(--groups "$(stat -c %g /dev/kvm)")
  else
    echo "::warning::this host has no /dev/kvm: a worker that boots a VM will not start" >&2
  fi
  # The launcher may remove every container of this daemon: all are the group's.
  setpriv --reuid "${user%:*}" --regid "${user#*:}" "${groups[@]}" \
    env --default-signal=INT,QUIT HARNESS_E2E_OWN_DOCKER=1 bash scripts/run_exact_stack_group.sh &
  launcher=$!
  # A stopped container stops the group first: the launcher takes its stack
  # down, then the daemon its containers.
  trap 'kill -TERM "$launcher" 2>/dev/null || true' INT TERM
  wait "$launcher" || status=$?
  while kill -0 "$launcher" 2>/dev/null; do wait "$launcher" || status=$?; done
  stop_daemon
  return "$status"
}

# TERM, 30 s to stop its containers and exit, then KILL: a daemon that hangs
# on its way out never holds the group's job.
stop_daemon() {
  local try
  kill -TERM "$daemon" 2>/dev/null || return 0
  for ((try = 0; try < 30; try++)); do
    case "$(ps -o stat= -p "$daemon")" in "" | Z*) break ;; esac
    sleep 1
  done
  kill -KILL "$daemon" 2>/dev/null || true
  wait "$daemon" 2>/dev/null || true
}

package() {
  local workflow=${1:?package needs the workflow identity} root
  shift
  (($# > 0)) || usage
  for root in "$@"; do
    python3 scripts/exact_stack_campaign.py package \
      --root "$root" \
      --contract "$root/stack-lock.json" \
      --workflow "$workflow" \
      --output "$root/bundle-manifest.json"
  done
}

restore() {
  local bundles=${HARNESS_E2E_GROUP_ARTIFACTS:-target/downloaded-groups}
  local selected=target/selected-group-artifacts.json contract campaign root group name destination
  rm -rf target/harness-e2e-campaign
  # A selected bundle that is not there was lost on the way here: nothing is
  # laid out, so no campaign is aggregated without it.
  if [[ -f "$selected" ]]; then
    while IFS= read -r name; do
      [[ -d "$bundles/$name" ]] || { echo "selected group artifact $name is not in $bundles" >&2; exit 1; }
    done < <(jq -r '.[].name' "$selected")
  fi
  while IFS= read -r contract; do
    campaign=$(basename "$contract" .json)
    root=target/harness-e2e-campaign/$campaign
    mkdir -p "$root/groups"
    cp "$contract" "$root/stack-lock.json"
    while IFS= read -r group; do
      name=""
      [[ ! -f "$selected" ]] || name=$(jq -r --arg job "$campaign · $group" '.[$job].name // empty' "$selected")
      destination=$root/groups/$group
      if [[ -n "$name" && -d "$bundles/$name" ]]; then
        # Linked, not moved: a group bundle stays where the next attempt looks
        # for it, without taking its size again. The aggregator writes new
        # files and removes others, never changing one in place.
        cp -al "$bundles/$name" "$destination" 2>/dev/null \
          || { rm -rf "$destination" && cp -a "$bundles/$name" "$destination"; }
      else
        mkdir -p "$destination"
        jq -n --arg group_id "$group" --arg campaign_id "$campaign" \
          '{phase:"workflow_artifact_download",outcome:"infra_failed",campaign_id:$campaign_id,group_id:$group_id,error:"group observation artifact was not available"}' \
          >"$destination/failure.json"
      fi
    done < <(python3 scripts/exact_stack_campaign.py groups --contract "$contract")
  done < <(find "$contracts" -name '*.json' ! -name resolution.json | sort)
}

aggregate() {
  # Aggregated by the runner the stack ran, as the suite was materialized by
  # it: one release scores what it executed.
  local runner root
  runner=$(python3 scripts/prepare_execution.py runner-binary \
    --lock "$contract_dir/worker-compose.lock" --work-dir "$(mktemp -d)")
  for root in target/harness-e2e-campaign/*/; do
    python3 scripts/exact_stack_campaign.py manifest \
      --contract "$root/stack-lock.json" \
      --output "$root/campaign-manifest.json"
    python3 scripts/run_e2e_campaign.py \
      "$root/campaign-manifest.json" \
      --e2e-bin "$runner" \
      --aggregate-existing-root "$root/groups" \
      --execution-id "${EXECUTION_KEY:?EXECUTION_KEY names the execution}" \
      --summary "$root/campaign-summary.json" \
      --bundle "$root/campaign-bundle.json"
  done
  jq -s '{campaigns: .}' target/harness-e2e-campaign/*/campaign-summary.json \
    >target/harness-e2e-campaign/execution-summary.json
}

case "${1:-}" in
  prepare)
    case "${2:-}" in
      resolve) resolve ;;
      build) build ;;
      materialize) materialize ;;
      preflight) preflight ;;
      assemble) assemble ;;
      fixtures) fixtures ;;
      *) usage ;;
    esac
    ;;
  group) group ;;
  package)
    shift
    package "$@"
    ;;
  finalize)
    case "${2:-}" in
      restore) restore ;;
      aggregate) aggregate ;;
      "")
        restore
        aggregate
        ;;
      *) usage ;;
    esac
    ;;
  *) usage ;;
esac
