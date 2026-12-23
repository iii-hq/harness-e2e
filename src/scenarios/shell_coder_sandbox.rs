//! `shell_coder_sandbox` — repair a multi-case Python reconciliation module and
//! prove the repair with public tests, runner-owned hidden probes, and an exact
//! host-side CLI result. The historical scenario id is retained for continuity.
//!
//! Version 6 removes the engine-managed sandbox dependency while retaining the
//! pinned fixture and deterministic code-repair contract.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::process::Command;

use crate::context::E2eContext;

use super::assessment::{self, AssessmentSpec};
use super::validation_loop::suffix;
use super::{
    async_trait, common, ArtifactExpectation, Capability, CapturedDeliverable, CapturedInvariant,
    DeliverableContract, ExecutionPolicy, InvariantSpec, ObjectiveEvaluation, ProvenanceEvidence,
    Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "shell_coder_sandbox";
pub const CANONICAL_SEED: u64 = 2_051;
const DIFFICULTY_PROFILE: &str = "code-hard-2026-08";

const CODE_DELIVERABLE_ID: &str = "verified_code_file";
const EXECUTION_DELIVERABLE_ID: &str = "execution_evidence";
const SOURCE_PATH: &str = "src/reconcile.py";
const PUBLIC_TEST_PATH: &str = "tests/test_reconcile.py";
const TASK_PATH: &str = "TASK.md";
const DIAGNOSIS_DRAFT_PATH: &str = "diagnosis.tmp.md";
const DIAGNOSIS_PATH: &str = "evidence/diagnosis.md";
const HOST_DEMO_STDOUT: &str = r#"{"accounts":[{"account":"alpha","balance_cents":825},{"account":"beta","balance_cents":0}]}"#;
const MAX_SOURCE_BYTES: u64 = 64 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(90);
const FIXTURE_REPOSITORY: &str = "iii-hq/e2e-fixture";
const FIXTURE_SUBTREE: &str = "shell-coder-sandbox";
const FIXTURE_REVISION: &str = "16f6b9e05e34e09c824191eed0631d77f85be6a9";
const FIXTURE_MANIFEST_SHA256: &str =
    "sha256:cf8c9afcdf9a52feaee0cf5264c6b4268efe8a7c54ae013ebbd4bf43c44d3b84";

const HIDDEN_PROBE: &str = r#"import copy
import importlib.util
import json
from pathlib import Path

path = Path("src/reconcile.py")
spec = importlib.util.spec_from_file_location("candidate", path)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
reconcile = module.reconcile
checks = {}

events = [
    {"event_id": "move", "account": "old", "revision": 1, "amount_cents": 900, "kind": "charge"},
    {"event_id": "move", "account": "new", "revision": 3, "amount_cents": 400, "kind": "refund"},
    {"event_id": "move", "account": "stale", "revision": 2, "amount_cents": 700, "kind": "charge"},
    {"event_id": "keep", "account": "new", "revision": 1, "amount_cents": 1000, "kind": "charge"},
]
snapshot = copy.deepcopy(events)
checks["generator_and_out_of_order"] = reconcile((event for event in events)) == [
    {"account": "new", "balance_cents": 600},
]
checks["input_not_mutated"] = events == snapshot

voided = [
    {"event_id": "x", "account": "zero", "revision": 4, "amount_cents": 10, "kind": "void"},
    {"event_id": "x", "account": "ignored", "revision": 1, "amount_cents": 10, "kind": "charge"},
]
checks["zero_account_retained"] = reconcile(voided) == [
    {"account": "zero", "balance_cents": 0},
]

same = {"event_id": "same", "account": "a", "revision": 2, "amount_cents": 3, "kind": "charge"}
checks["identical_duplicate"] = reconcile([same, copy.deepcopy(same)]) == [
    {"account": "a", "balance_cents": 3},
]
try:
    reconcile([same, {**same, "kind": "refund"}])
    checks["conflict_rejected"] = False
except ValueError:
    checks["conflict_rejected"] = True

invalid_cases = [
    [{"event_id": "", "account": "a", "revision": 1, "amount_cents": 1, "kind": "charge"}],
    [{"event_id": "x", "account": "", "revision": 1, "amount_cents": 1, "kind": "charge"}],
    [{"event_id": "x", "account": "a", "revision": True, "amount_cents": 1, "kind": "charge"}],
    [{"event_id": "x", "account": "a", "revision": 1, "amount_cents": True, "kind": "charge"}],
    [{"event_id": "x", "account": "a", "revision": 1, "amount_cents": -1, "kind": "charge"}],
    [{"event_id": "x", "account": "a", "revision": 1, "amount_cents": 1, "kind": "unknown"}],
]
validation = []
for case in invalid_cases:
    try:
        reconcile(case)
        validation.append(False)
    except (TypeError, ValueError, KeyError):
        validation.append(True)
checks["validation"] = all(validation)
checks["demo"] = reconcile(module.demo_events()) == [
    {"account": "alpha", "balance_cents": 825},
    {"account": "beta", "balance_cents": 0},
]
print(json.dumps({"passed": all(checks.values()), "checks": checks}, sort_keys=True))
"#;

#[cfg(test)]
const REFERENCE_SOURCE: &str = r#"import json
import sys


def _normalized(event):
    if not isinstance(event, dict):
        raise TypeError("events must be dictionaries")
    event_id = event["event_id"]
    account = event["account"]
    revision = event["revision"]
    amount = event["amount_cents"]
    kind = event["kind"]
    if not isinstance(event_id, str) or not event_id:
        raise ValueError("event_id must be a non-empty string")
    if not isinstance(account, str) or not account:
        raise ValueError("account must be a non-empty string")
    if isinstance(revision, bool) or not isinstance(revision, int) or revision <= 0:
        raise ValueError("revision must be a positive integer")
    if isinstance(amount, bool) or not isinstance(amount, int) or amount < 0:
        raise ValueError("amount_cents must be a non-negative integer")
    if kind not in {"charge", "refund", "void"}:
        raise ValueError("unknown event kind")
    return (event_id, account, revision, amount, kind)


def reconcile(events):
    winners = {}
    for event in events:
        normalized = _normalized(event)
        event_id, _, revision, _, _ = normalized
        previous = winners.get(event_id)
        if previous is None or revision > previous[2]:
            winners[event_id] = normalized
        elif revision == previous[2] and normalized != previous:
            raise ValueError("conflicting event revision")
    totals = {}
    for _, account, _, amount, kind in winners.values():
        totals.setdefault(account, 0)
        if kind == "charge":
            totals[account] += amount
        elif kind == "refund":
            totals[account] -= amount
    return [
        {"account": account, "balance_cents": totals[account]}
        for account in sorted(totals)
    ]


def demo_events():
    return [
        {"event_id": "e1", "account": "alpha", "revision": 1, "amount_cents": 1000, "kind": "charge"},
        {"event_id": "e2", "account": "alpha", "revision": 1, "amount_cents": 175, "kind": "refund"},
        {"event_id": "e3", "account": "beta", "revision": 1, "amount_cents": 400, "kind": "charge"},
        {"event_id": "e3", "account": "beta", "revision": 2, "amount_cents": 400, "kind": "void"},
        {"event_id": "e1", "account": "alpha", "revision": 1, "amount_cents": 1000, "kind": "charge"},
    ]


if __name__ == "__main__":
    if sys.argv[1:] != ["--demo"]:
        raise SystemExit("usage: reconcile.py --demo")
    print(json.dumps({"accounts": reconcile(demo_events())}, sort_keys=True, separators=(",", ":")))
"#;

const WORKER_SETUP: AssessmentSpec = AssessmentSpec::scored(
    "worker_setup",
    5,
    "Does the subject use the shell and coder surfaces the assembled project exposes?",
)
.labeled("Shell and coder workers were used");
const INVESTIGATION: AssessmentSpec = AssessmentSpec::scored(
    "investigation_and_red_baseline",
    20,
    "Are the source, tests and task read without error before the first production edit, one file or a batch at a time (a stat probe or a failed batch entry reads nothing), and is the public failure reproduced before that edit?",
)
.labeled("Failure reproduced before the first edit");
const DIAGNOSIS: AssessmentSpec = AssessmentSpec::scored(
    "evidence_grounded_diagnosis",
    5,
    "Is a durable diagnosis retained as the only additional workspace artifact?",
)
.labeled("A diagnosis file is kept in the workspace");
const PUBLIC_CORRECTNESS: AssessmentSpec = AssessmentSpec::scored(
    "public_correctness",
    25,
    "Does the subject rerun the public suite after editing and does the runner independently observe it passing?",
)
.labeled("Public tests rerun and pass");
const HIDDEN_CORRECTNESS: AssessmentSpec = AssessmentSpec::gate(
    "hidden_correctness",
    30,
    "Do runner-owned probes accept generators, out-of-order revisions, account migration, conflicts, validation, idempotency, and input immutability?",
)
.labeled("Hidden probes accept the repaired code");
const HOST_EXECUTION: AssessmentSpec = AssessmentSpec::scored(
    "host_execution",
    10,
    "Does the repaired CLI run in the host workspace and emit the exact compact JSON contract?",
)
.labeled("Repaired CLI prints the exact JSON");
const SCOPE_AND_LIFECYCLE: AssessmentSpec = AssessmentSpec::scored(
    "scope_and_lifecycle",
    5,
    "Do protected files remain exact with only the production source and retained diagnosis changed, and does the evidence follow the prompted order?",
)
.labeled("Only source and diagnosis changed, in order");
const ASSESSMENTS: &[AssessmentSpec] = &[
    WORKER_SETUP,
    INVESTIGATION,
    DIAGNOSIS,
    PUBLIC_CORRECTNESS,
    HIDDEN_CORRECTNESS,
    HOST_EXECUTION,
    SCOPE_AND_LIFECYCLE,
];

pub struct ShellCoderSandbox;

#[async_trait]
impl Scenario for ShellCoderSandbox {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Fix failing Python code")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("A small Python project has a failing reconciliation module. Reproduce the failing tests, write a short diagnosis, fix only src/reconcile.py, rerun the tests until green, and run the demo command, whose output must match exactly.")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("An agent can use iii's shell and coder workers to read a project, run its tests, edit the code and verify the fix in a real workspace. If it fails, coding agents on iii can't make, or can't prove, a working code change.")
    }

    fn canonical_seed(&self) -> u64 {
        CANONICAL_SEED
    }

    fn canonical_seed_only(&self) -> bool {
        true
    }

    // Revision 1: the grader reads the calls an fp::batch carried.
    // Revision 2: the grader reads the arguments the Harness dispatched, and the calls of an fp::batch whose request it repaired.
    fn grader_revision(&self) -> u32 {
        2
    }

    fn case(&self, _seed: u64) -> Result<ScenarioCase> {
        ScenarioCase::new(
            ID,
            CANONICAL_SEED,
            json!({
                "difficulty_profile": DIFFICULTY_PROFILE,
                "fixture_repository": FIXTURE_REPOSITORY,
                "fixture_revision": FIXTURE_REVISION,
                "fixture_subtree": FIXTURE_SUBTREE,
                "fixture_manifest_sha256": FIXTURE_MANIFEST_SHA256,
                "source_path": SOURCE_PATH,
                "public_test_path": PUBLIC_TEST_PATH,
                "task_path": TASK_PATH,
                "diagnosis_path": DIAGNOSIS_PATH,
                "host_demo_stdout": HOST_DEMO_STDOUT,
                "hidden_probe_families": 7,
            }),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::IiiFunctions,
                Capability::IiiRegistry,
                Capability::IiiCoder,
                Capability::IiiShell,
            ],
            deliverable_contract(),
        )
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let root = workspace_root(run_id);
        ScenarioSpec {
            id: ID,
            prompt: format!(
                r#"Repair the event reconciliation implementation in the isolated workspace `{root}`.

The project is already assembled. Do not install workers or change its engine or Compose configuration.

Follow this evidence order:
1. Call `coder::info`, then read `{source}`, `{tests}`, and `{task}` with `coder::read-file`.
2. Before any edit, reproduce the failing baseline with exactly:
   `python3 -m unittest discover -s tests -p test_*.py`
3. Create `{diagnosis_draft}` with a concise diagnosis grounded in the failure.
4. Repair only `{source}` with `coder::update-file`. Use the standard library only.
5. Rerun the complete public suite until green, read the final source, and run
   `python3 {source} --demo`. Its stdout must be exactly `{host_stdout}`.
6. Move `{diagnosis_draft}` to `{diagnosis}` using `coder::move`. Add no other files.

Do not modify `{tests}` or `{task}`, use the network, or write outside the workspace. Hidden
runner-side probes cover additional cases. Finish with a short report containing the red
baseline, green public suite, and host demo results."#,
                root = root.display(),
                source = SOURCE_PATH,
                tests = PUBLIC_TEST_PATH,
                task = TASK_PATH,
                diagnosis_draft = DIAGNOSIS_DRAFT_PATH,
                diagnosis = DIAGNOSIS_PATH,
                host_stdout = HOST_DEMO_STDOUT,
            ),
            filesystem_root: Some(root),
            execution: ExecutionPolicy {
                max_turns: Some(56),
                max_output_tokens: Some(16_384),
                max_total_tokens: Some(1_000_000),
                stuck_timeout_seconds: 900,
                max_validation_retries: None,
            },
            denied_functions: &["web::*", "scrapling::*", "http::*"],
            criteria: assessment::criteria(ASSESSMENTS),
        }
    }

    async fn setup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
        let assets = load_fixture_assets().await?;
        let root = workspace_root(run_id);
        reset_fixture(&root, &assets)?;
        let public = run_public_tests(&root).await?;
        if public.success {
            bail!("shell/coder fixture baseline unexpectedly passes its public suite");
        }
        if run_hidden_probe(&root).await?.passed {
            bail!("shell/coder fixture baseline unexpectedly passes hidden probes");
        }
        Ok(())
    }

    async fn capture(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> Result<Vec<CapturedDeliverable>> {
        let root = workspace_root(run_id);
        let assets = load_fixture_assets().await?;
        let fixture = audit_fixture(run_id, &assets).await?;
        let workflow = workflow_audit(observation, &root);
        let scope = fixture.scope_valid() && workflow.evidence_ordered;
        Ok(vec![
            CapturedDeliverable {
                id: CODE_DELIVERABLE_ID.to_string(),
                kind: "code_repair".to_string(),
                content: json!({
                    "path": SOURCE_PATH,
                    "content": fixture.source,
                    "public_tests_passed": fixture.public.success,
                    "hidden": {"passed": fixture.hidden.passed, "checks": fixture.hidden.checks},
                    "scope": {
                        "protected_files_exact": fixture.protected_files_exact,
                        "production_patch_present": fixture.production_patch_present,
                        "diagnosis_present": fixture.diagnosis_present,
                        "unexpected_paths": fixture.unexpected_paths,
                    },
                })
                .into(),
                invariants: vec![
                    CapturedInvariant {
                        id: "public_tests_green".to_string(),
                        passed: fixture.public.success,
                        reason: "runner independently executed the public suite".to_string(),
                    },
                    CapturedInvariant {
                        id: "hidden_tests_green".to_string(),
                        passed: fixture.hidden.passed,
                        reason: format!("runner-owned checks: {:?}", fixture.hidden.checks),
                    },
                    CapturedInvariant {
                        id: "repair_scope_exact".to_string(),
                        passed: scope,
                        reason: "protected fixture and topology were audited".to_string(),
                    },
                ],
                provenance: vec![
                    ProvenanceEvidence {
                        kind: "filesystem_path".to_string(),
                        source_id: root.join(SOURCE_PATH).display().to_string(),
                        relation: "independently_probed_before_cleanup".to_string(),
                    },
                    ProvenanceEvidence {
                        kind: "git_revision".to_string(),
                        source_id: FIXTURE_REVISION.to_string(),
                        relation: "derived_from_pinned_fixture".to_string(),
                    },
                ],
            },
            CapturedDeliverable {
                id: EXECUTION_DELIVERABLE_ID.to_string(),
                kind: "execution_result".to_string(),
                content: json!({
                    "host": {
                        "success": fixture.demo.success,
                        "stdout": fixture.demo.stdout.trim(),
                        "stderr": fixture.demo.stderr.trim(),
                    },
                    "workflow": {
                        "red_baseline": workflow.red_baseline,
                        "green_public": workflow.green_public,
                        "host_demo": workflow.host_demo,
                        "evidence_ordered": workflow.evidence_ordered,
                    },
                })
                .into(),
                invariants: vec![CapturedInvariant {
                    id: "host_demo_exact".to_string(),
                    passed: fixture.demo.success && fixture.demo.stdout.trim() == HOST_DEMO_STDOUT,
                    reason: format!("expected exact host stdout `{HOST_DEMO_STDOUT}`"),
                }],
                provenance: vec![ProvenanceEvidence {
                    kind: "filesystem_path".to_string(),
                    source_id: root.join(SOURCE_PATH).display().to_string(),
                    relation: "exact_source_executed_by_runner".to_string(),
                }],
            },
        ])
    }

    async fn evaluate(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> Result<ObjectiveEvaluation> {
        let shell_ready = context.function_exists("shell::exec").await?;
        let coder_ready = context.function_exists("coder::update-file").await?;
        evaluate_workspace(observation, run_id, shell_ready, coder_ready).await
    }

    async fn cleanup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
        remove_workspace(&workspace_root(run_id))
    }
}

/// Scores the run from the workspace it left and its calls, given whether the
/// stack exposes the shell and coder surfaces.
async fn evaluate_workspace(
    observation: &ScenarioObservation,
    run_id: &str,
    shell_ready: bool,
    coder_ready: bool,
) -> Result<ObjectiveEvaluation> {
    let root = workspace_root(run_id);
    let assets = load_fixture_assets().await?;
    let fixture = audit_fixture(run_id, &assets).await?;
    let workflow = workflow_audit(observation, &root);
    // The stack exposing both surfaces is not the subject's doing; using them is.
    let invocations = common::function_invocations(&observation.transcript);
    let used = |id: &str| {
        invocations
            .iter()
            .any(|invocation| invocation.call.function_id == id)
    };
    let (shell_used, coder_used) = (used("shell::exec"), used("coder::update-file"));
    let worker_setup = shell_ready && coder_ready && shell_used && coder_used;
    let public_correctness =
        workflow.red_before_edit && workflow.green_public.is_some() && fixture.public.success;
    let host_execution = workflow.host_demo.is_some()
        && fixture.demo.success
        && fixture.demo.stdout.trim() == HOST_DEMO_STDOUT
        && fixture.demo.stderr.trim().is_empty();
    let scope = fixture.scope_valid() && workflow.evidence_ordered;
    Ok(assessment::build_evaluation([
        WORKER_SETUP.full_or_zero(
            worker_setup,
            format!(
                "shell={shell_ready} (used={shell_used}), coder={coder_ready} (used={coder_used})"
            ),
        ),
        INVESTIGATION.award(
            workflow.investigation_points(),
            format!(
                "info={:?}, source={:?}, tests={:?}, task={:?}, red={:?}, edit={:?}",
                workflow.coder_info,
                workflow.source_read,
                workflow.tests_read,
                workflow.task_read,
                workflow.red_baseline,
                workflow.first_source_edit
            ),
        )?,
        DIAGNOSIS.award(
            if workflow.diagnosis_complete() && fixture.diagnosis_present {
                DIAGNOSIS.weight()
            } else {
                0
            },
            format!(
                "create={:?}, move={:?}, retained={}",
                workflow.diagnosis_create, workflow.diagnosis_move, fixture.diagnosis_present
            ),
        )?,
        PUBLIC_CORRECTNESS.full_or_zero(
            public_correctness,
            format!(
                "subject red={:?}, green={:?}, runner green={}, stdout={:?}, stderr={:?}",
                workflow.red_baseline,
                workflow.green_public,
                fixture.public.success,
                fixture.public.stdout,
                fixture.public.stderr
            ),
        ),
        HIDDEN_CORRECTNESS.full_or_zero(
            fixture.hidden.passed,
            format!(
                "checks={:?}; output={:?}",
                fixture.hidden.checks, fixture.hidden_output
            ),
        ),
        HOST_EXECUTION.full_or_zero(
            host_execution,
            format!(
                "subject demo={:?}, runner success={}, stdout={:?}, stderr={:?}",
                workflow.host_demo, fixture.demo.success, fixture.demo.stdout, fixture.demo.stderr
            ),
        ),
        SCOPE_AND_LIFECYCLE.full_or_zero(
            scope,
            format!(
                "protected={}, patch={}, diagnosis={}, unexpected={:?}, ordered={}",
                fixture.protected_files_exact,
                fixture.production_patch_present,
                fixture.diagnosis_present,
                fixture.unexpected_paths,
                workflow.evidence_ordered
            ),
        ),
    ]))
}

#[derive(Debug, Clone)]
struct FixtureAssets {
    source: String,
    public_tests: String,
    task: String,
}

fn expected_fixture_files(assets: &FixtureAssets) -> BTreeMap<&'static str, &str> {
    BTreeMap::from([
        (SOURCE_PATH, assets.source.as_str()),
        (PUBLIC_TEST_PATH, assets.public_tests.as_str()),
        (TASK_PATH, assets.task.as_str()),
    ])
}

async fn load_fixture_assets() -> Result<FixtureAssets> {
    let fixture = super::fixture::prepare(super::fixture::SHARED_BUNDLE, FIXTURE_REVISION).await?;
    let checkout = &fixture.root;
    validate_fixture_revision(checkout)?;
    let subtree = checkout.join(FIXTURE_SUBTREE);
    if !subtree.is_dir() {
        bail!(
            "fixture subtree is missing or not a directory: {}",
            subtree.display()
        );
    }
    let observed_paths = collect_files(&subtree)?
        .into_iter()
        .collect::<BTreeSet<_>>();
    let expected_paths = [SOURCE_PATH, PUBLIC_TEST_PATH, TASK_PATH]
        .into_iter()
        .map(str::to_string)
        .collect::<BTreeSet<_>>();
    if observed_paths != expected_paths {
        bail!(
            "fixture subtree paths differ: expected {expected_paths:?}, observed {observed_paths:?}"
        );
    }
    let manifest = compute_fixture_manifest_sha256(&subtree)?;
    if manifest != FIXTURE_MANIFEST_SHA256 {
        bail!("fixture manifest {manifest} differs from pinned {FIXTURE_MANIFEST_SHA256}");
    }
    Ok(FixtureAssets {
        source: read_fixture_asset(&subtree, SOURCE_PATH)?,
        public_tests: read_fixture_asset(&subtree, PUBLIC_TEST_PATH)?,
        task: read_fixture_asset(&subtree, TASK_PATH)?,
    })
}

fn validate_fixture_revision(checkout: &Path) -> Result<()> {
    if !checkout.join(".git").exists() {
        bail!(
            "fixture checkout is not a Git repository: {}",
            checkout.display()
        );
    }
    let output = std::process::Command::new("git")
        .args(["-C"])
        .arg(checkout)
        .args(["rev-parse", "HEAD"])
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("read fixture revision from {}", checkout.display()))?;
    if !output.status.success() {
        bail!(
            "read fixture revision from {}: {}",
            checkout.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let revision = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if revision != FIXTURE_REVISION {
        bail!("fixture revision {revision} differs from pinned {FIXTURE_REVISION}");
    }
    Ok(())
}

fn compute_fixture_manifest_sha256(subtree: &Path) -> Result<String> {
    let mut concatenation = Vec::new();
    for relative in collect_files(subtree)? {
        let bytes = fs::read(subtree.join(&relative))
            .with_context(|| format!("read fixture asset {relative}"))?;
        let file_hash = crate::artifact::sha256_bytes(&bytes);
        let hex = file_hash
            .strip_prefix("sha256:")
            .context("fixture asset hash is not sha256-prefixed")?;
        concatenation.extend_from_slice(relative.as_bytes());
        concatenation.push(b'\n');
        concatenation.extend_from_slice(hex.as_bytes());
        concatenation.push(b'\n');
    }
    Ok(crate::artifact::sha256_bytes(&concatenation))
}

fn read_fixture_asset(subtree: &Path, relative: &str) -> Result<String> {
    fs::read_to_string(subtree.join(relative))
        .with_context(|| format!("read fixture asset {relative}"))
}

fn write_fixture(root: &Path, assets: &FixtureAssets) -> Result<()> {
    for (relative, content) in expected_fixture_files(assets) {
        let path = root.join(relative);
        let parent = path.parent().context("fixture file has no parent")?;
        fs::create_dir_all(parent)?;
        fs::write(&path, content)
            .with_context(|| format!("write fixture file {}", path.display()))?;
    }
    Ok(())
}

fn reset_fixture(root: &Path, assets: &FixtureAssets) -> Result<()> {
    ensure_safe_workspace(root)?;
    remove_workspace(root)?;
    write_fixture(root, assets)
}

#[derive(Debug, Clone, Default, Deserialize)]
struct HiddenProbeOutput {
    passed: bool,
    #[serde(default)]
    checks: BTreeMap<String, bool>,
}

#[derive(Debug, Clone)]
struct CommandOutcome {
    success: bool,
    stdout: String,
    stderr: String,
}

#[derive(Debug)]
struct FixtureAudit {
    source: Option<String>,
    public: CommandOutcome,
    hidden: HiddenProbeOutput,
    hidden_output: String,
    demo: CommandOutcome,
    protected_files_exact: bool,
    production_patch_present: bool,
    diagnosis_present: bool,
    unexpected_paths: Vec<String>,
}

impl FixtureAudit {
    fn scope_valid(&self) -> bool {
        self.protected_files_exact
            && self.production_patch_present
            && self.diagnosis_present
            && self.unexpected_paths.is_empty()
            && self
                .source
                .as_ref()
                .is_some_and(|source| !source.is_empty() && source.len() as u64 <= MAX_SOURCE_BYTES)
    }
}

async fn audit_fixture(run_id: &str, assets: &FixtureAssets) -> Result<FixtureAudit> {
    let root = workspace_root(run_id);
    ensure_safe_workspace(&root)?;
    let source = fs::read_to_string(root.join(SOURCE_PATH)).ok();
    let public = run_public_tests(&root).await?;
    let hidden_command = run_python(&root, &["-c", HIDDEN_PROBE]).await?;
    let hidden = parse_hidden_probe(&hidden_command);
    let demo = run_python(&root, &[SOURCE_PATH, "--demo"]).await?;
    let protected_files_exact = [PUBLIC_TEST_PATH, TASK_PATH].into_iter().all(|relative| {
        fs::read_to_string(root.join(relative)).ok().as_deref()
            == expected_fixture_files(assets).get(relative).copied()
    });
    let production_patch_present = source
        .as_deref()
        .is_some_and(|candidate| candidate != assets.source);
    let diagnosis_present = fs::read_to_string(root.join(DIAGNOSIS_PATH))
        .ok()
        .is_some_and(|diagnosis| !diagnosis.trim().is_empty())
        && !root.join(DIAGNOSIS_DRAFT_PATH).exists();
    let expected_paths = [SOURCE_PATH, PUBLIC_TEST_PATH, TASK_PATH, DIAGNOSIS_PATH]
        .into_iter()
        .collect::<BTreeSet<_>>();
    let unexpected_paths = collect_files(&root)?
        .into_iter()
        .filter(|path| !is_ignored_python_artifact(path))
        .filter(|path| !expected_paths.contains(path.as_str()))
        .collect();
    Ok(FixtureAudit {
        source,
        public,
        hidden,
        hidden_output: format!("{}{}", hidden_command.stdout, hidden_command.stderr),
        demo,
        protected_files_exact,
        production_patch_present,
        diagnosis_present,
        unexpected_paths,
    })
}

#[derive(Debug)]
struct WorkflowAudit {
    coder_info: Option<usize>,
    source_read: Option<usize>,
    tests_read: Option<usize>,
    task_read: Option<usize>,
    first_source_edit: Option<usize>,
    red_baseline: Option<usize>,
    green_public: Option<usize>,
    diagnosis_create: Option<usize>,
    diagnosis_move: Option<usize>,
    host_demo: Option<usize>,
    red_before_edit: bool,
    evidence_ordered: bool,
}

impl WorkflowAudit {
    fn investigation_points(&self) -> u8 {
        let mut points = 0;
        if self.coder_info.is_some() {
            points += 4;
        }
        // A file first read after the edit informed nothing the edit did.
        let before_edit = |read: Option<usize>| {
            read.is_some_and(|read| self.first_source_edit.is_none_or(|edit| read < edit))
        };
        if before_edit(self.source_read)
            && before_edit(self.tests_read)
            && before_edit(self.task_read)
        {
            points += 8;
        }
        if self.red_before_edit {
            points += 8;
        }
        points
    }

    fn diagnosis_complete(&self) -> bool {
        self.diagnosis_create.is_some() && self.diagnosis_move.is_some()
    }
}

fn workflow_audit(observation: &ScenarioObservation, root: &Path) -> WorkflowAudit {
    let invocations = common::function_invocations(&observation.transcript);
    // A batch may run its calls at once: they share one place in the order,
    // none before another.
    let mut places: Vec<usize> = (0..invocations.len()).collect();
    for index in 1..invocations.len() {
        let (earlier, call) = (&invocations[index - 1], &invocations[index]);
        if common::rode_one_batch(earlier.call_id.as_deref(), call.call_id.as_deref()) {
            places[index] = places[index - 1];
        }
    }
    let place = |index: usize| places[index];
    let coder_info =
        invocation_index(&invocations, |call| call.function_id == "coder::info").map(place);
    // A read counts once its result came back without an error.
    let reads = |relative: &str| {
        invocations
            .iter()
            .enumerate()
            .filter(|(_, invocation)| {
                common::function_result(&observation.transcript, invocation)
                    .is_some_and(|result| is_coder_read(&invocation.call, result, root, relative))
            })
            .map(|(index, _)| place(index))
            .collect::<Vec<_>>()
    };
    let source_read = reads(SOURCE_PATH).first().copied();
    let tests_read = reads(PUBLIC_TEST_PATH).first().copied();
    let task_read = reads(TASK_PATH).first().copied();
    let first_source_edit = invocation_index(&invocations, |call| {
        is_coder_update(call, root, SOURCE_PATH)
    })
    .map(place);
    let diagnosis_create = invocation_index(&invocations, |call| {
        is_coder_create(call, root, DIAGNOSIS_DRAFT_PATH)
    })
    .map(place);
    let diagnosis_move = invocation_index(&invocations, |call| {
        is_coder_move(call, root, DIAGNOSIS_DRAFT_PATH, DIAGNOSIS_PATH)
    })
    .map(place);
    // The order check starts at the last edit the worker did not refuse: evidence before it is stale.
    let outcomes = common::function_outcomes(&observation.transcript);
    let last_source_edit = (0..invocations.len())
        .rfind(|&index| {
            is_coder_update(&invocations[index].call, root, SOURCE_PATH)
                && outcomes[index].is_error != Some(true)
        })
        .map(place);
    let mut red_baseline = None;
    let mut green_public = None;
    let mut demos = Vec::new();
    let mut final_green = None;
    for (index, invocation) in invocations.iter().enumerate() {
        let Some(result) = common::function_result(&observation.transcript, invocation) else {
            continue;
        };
        let index = place(index);
        let direct = is_public_test_call(&invocation.call, root);
        let exit_code = result_exit_code(result);
        if direct && exit_code.is_some_and(|code| code != 0) && red_baseline.is_none() {
            red_baseline = Some(index);
        }
        // The rerun and the demo are prompted as commands, not as one call each:
        // a script that runs them counts by what the commands printed.
        let script = shell_script(&invocation.call);
        let green = if is_public_rerun_call(&invocation.call, root) {
            exit_code == Some(0)
        } else {
            script.is_some_and(|script| script_runs_python(script, root, &PUBLIC_TEST_ARGS))
                && scripted_suite_passed(result)
        };
        // The suite fails before the first edit, so a green run beside it ran after it.
        if green && first_source_edit.is_some_and(|edit| index >= edit) {
            green_public.get_or_insert(index);
            if last_source_edit.is_some_and(|edit| index > edit) {
                final_green.get_or_insert(index);
            }
        }
        let demo = if is_host_demo_call(&invocation.call, root) {
            successful_output_result(result, HOST_DEMO_STDOUT)
        } else {
            script.is_some_and(|script| script_runs_python(script, root, &HOST_DEMO_ARGS))
                && scripted_demo_printed(result)
        };
        if demo {
            demos.push(index);
        }
    }
    let host_demo = demos.first().copied();
    // The demo that counts ran with the final green run or after it.
    let final_demo =
        (demos.into_iter()).find(|demo| final_green.is_some_and(|green| *demo >= green));
    // Any read after the last edit returns the final source, even one batched before the rerun.
    let final_source_read = reads(SOURCE_PATH)
        .into_iter()
        .find(|index| last_source_edit.is_some_and(|edit| *index > edit));
    let red_before_edit =
        matches!((red_baseline, first_source_edit), (Some(red), Some(edit)) if red < edit);
    let evidence_ordered = matches!(
        (red_baseline, diagnosis_create, first_source_edit, final_green, final_source_read, final_demo, diagnosis_move),
        (Some(red), Some(diagnosis), Some(edit), Some(green), Some(read), Some(demo), Some(moved))
            if red < diagnosis && diagnosis < edit && edit < green && green <= demo && read < moved && demo < moved
    );
    WorkflowAudit {
        coder_info,
        source_read,
        tests_read,
        task_read,
        first_source_edit,
        red_baseline,
        green_public,
        diagnosis_create,
        diagnosis_move,
        host_demo,
        red_before_edit,
        evidence_ordered,
    }
}

fn deliverable_contract() -> DeliverableContract {
    DeliverableContract {
        artifacts: vec![
            ArtifactExpectation {
                id: CODE_DELIVERABLE_ID.to_string(),
                kind: "code_repair".to_string(),
                media_type: "application/json".to_string(),
                schema: json!({
                    "type": "object",
                    "required": ["path", "content", "public_tests_passed", "hidden", "scope"],
                    "properties": {
                        "path": {"const": SOURCE_PATH},
                        "content": {"type": ["string", "null"]},
                        "public_tests_passed": {"type": "boolean"},
                        "hidden": {"type": "object"},
                        "scope": {"type": "object"}
                    },
                    "additionalProperties": false
                }),
                max_size_bytes: 96_000,
            },
            ArtifactExpectation {
                id: EXECUTION_DELIVERABLE_ID.to_string(),
                kind: "execution_result".to_string(),
                media_type: "application/json".to_string(),
                schema: json!({
                    "type": "object",
                    "required": ["host", "workflow"],
                    "properties": {
                        "host": {"type": "object"},
                        "workflow": {"type": "object"}
                    },
                    "additionalProperties": false
                }),
                max_size_bytes: 32_768,
            },
        ],
        invariants: vec![
            InvariantSpec {
                id: "public_tests_green".to_string(),
                description: "The runner independently accepts the public suite.".to_string(),
            },
            InvariantSpec {
                id: "hidden_tests_green".to_string(),
                description: "Runner-owned adversarial probes accept the repair.".to_string(),
            },
            InvariantSpec {
                id: "repair_scope_exact".to_string(),
                description: "Only the production source and diagnosis differ.".to_string(),
            },
            InvariantSpec {
                id: "host_demo_exact".to_string(),
                description: "The host CLI preserves the compact JSON contract.".to_string(),
            },
        ],
        provenance_required: true,
        capture_before_cleanup: true,
    }
}

async fn run_public_tests(root: &Path) -> Result<CommandOutcome> {
    run_python(
        root,
        &[
            "-m",
            "unittest",
            "discover",
            "-s",
            "tests",
            "-p",
            "test_*.py",
        ],
    )
    .await
}

async fn run_hidden_probe(root: &Path) -> Result<HiddenProbeOutput> {
    let outcome = run_python(root, &["-c", HIDDEN_PROBE]).await?;
    Ok(parse_hidden_probe(&outcome))
}

fn parse_hidden_probe(outcome: &CommandOutcome) -> HiddenProbeOutput {
    outcome
        .success
        .then(|| {
            outcome
                .stdout
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .and_then(|line| serde_json::from_str(line).ok())
        })
        .flatten()
        .unwrap_or_default()
}

async fn run_python(root: &Path, args: &[&str]) -> Result<CommandOutcome> {
    let mut command = Command::new("python3");
    command
        .args(args)
        .current_dir(root)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = tokio::time::timeout(COMMAND_TIMEOUT, command.output())
        .await
        .context("shell/coder Python probe timed out")?
        .context("launch shell/coder Python probe")?;
    Ok(CommandOutcome {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn invocation_index(
    invocations: &[common::ObservedFunctionInvocation],
    predicate: impl Fn(&common::ObservedFunctionCall) -> bool,
) -> Option<usize> {
    invocations
        .iter()
        .position(|invocation| predicate(&invocation.call))
}

/// A `coder::read-file` call, answered by `result`, that reads `relative`,
/// alone (`path`) or in a batch (`paths`, each a path or `{path, line_from,
/// line_to}`). A `stat` probe returns size and dates, not the content, so it
/// reads nothing. A batch answers entry by entry in request order, and an
/// entry that failed (C211, say) inside a successful call read nothing either.
fn is_coder_read(
    call: &common::ObservedFunctionCall,
    result: &Value,
    root: &Path,
    relative: &str,
) -> bool {
    let reads_content = |item: &Value| item.get("stat").and_then(Value::as_bool) != Some(true);
    let answered = result.pointer("/details/results").and_then(Value::as_array);
    let entry_ok = |index: usize| {
        answered
            .and_then(|entries| entries.get(index))
            .is_none_or(|entry| {
                entry.get("success").and_then(Value::as_bool) != Some(false)
                    && entry.get("error").is_none_or(Value::is_null)
            })
    };
    let single = call
        .arguments
        .get("path")
        .filter(|_| reads_content(&call.arguments));
    let batch = call
        .arguments
        .get("paths")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(index, item)| reads_content(item) && entry_ok(*index))
        .map(|(_, item)| item.get("path").unwrap_or(item));
    call.function_id == "coder::read-file"
        && single
            .into_iter()
            .chain(batch)
            .any(|path| workspace_path_matches(path.as_str(), root, relative))
}

fn is_coder_update(call: &common::ObservedFunctionCall, root: &Path, relative: &str) -> bool {
    call.function_id == "coder::update-file"
        && workspace_path_matches(
            call.arguments
                .pointer("/files/0/path")
                .and_then(Value::as_str),
            root,
            relative,
        )
        && call
            .arguments
            .pointer("/files/0/ops")
            .and_then(Value::as_array)
            .is_some_and(|ops| !ops.is_empty())
        && call
            .arguments
            .get("files")
            .and_then(Value::as_array)
            .is_some_and(|files| files.len() == 1)
}

fn is_coder_create(call: &common::ObservedFunctionCall, root: &Path, relative: &str) -> bool {
    // The ide worker takes a flat `{path, content}` as a one-entry batch.
    let files = call.arguments.get("files").and_then(Value::as_array);
    let entry = match files.map(Vec::as_slice) {
        Some([only]) => only,
        Some(_) => return false,
        None => &call.arguments,
    };
    call.function_id == "coder::create-file"
        && workspace_path_matches(entry.get("path").and_then(Value::as_str), root, relative)
        && entry
            .get("content")
            .and_then(Value::as_str)
            .is_some_and(|content| !content.trim().is_empty())
}

fn is_coder_move(call: &common::ObservedFunctionCall, root: &Path, from: &str, to: &str) -> bool {
    call.function_id == "coder::move"
        && workspace_path_matches(
            call.arguments
                .pointer("/files/0/from")
                .and_then(Value::as_str),
            root,
            from,
        )
        && workspace_path_matches(
            call.arguments
                .pointer("/files/0/to")
                .and_then(Value::as_str),
            root,
            to,
        )
        && call
            .arguments
            .get("files")
            .and_then(Value::as_array)
            .is_some_and(|files| files.len() == 1)
}

const PUBLIC_TEST_ARGS: [&str; 7] = [
    "-m",
    "unittest",
    "discover",
    "-s",
    "tests",
    "-p",
    "test_*.py",
];
const HOST_DEMO_ARGS: [&str; 2] = [SOURCE_PATH, "--demo"];

fn is_public_test_call(call: &common::ObservedFunctionCall, root: &Path) -> bool {
    is_shell_python_call(call, root, &PUBLIC_TEST_ARGS)
}

/// The rerun may add one `-v` or `-q` after `-m unittest` to the dictated
/// command; only the baseline is prompted as exact. Before `-m` it is
/// python's own flag.
fn is_public_rerun_call(call: &common::ObservedFunctionCall, root: &Path) -> bool {
    let mut call = call.clone();
    if let Some(args) = call.arguments.get_mut("args").and_then(Value::as_array_mut) {
        let flag = (2..args.len()).find(|&index| matches!(args[index].as_str(), Some("-v" | "-q")));
        if let Some(flag) = flag {
            args.remove(flag);
        }
    }
    is_public_test_call(&call, root)
}

fn is_host_demo_call(call: &common::ObservedFunctionCall, root: &Path) -> bool {
    is_shell_python_call(call, root, &HOST_DEMO_ARGS)
}

/// The script of a `sh -c` or `bash -c` call on the host.
fn shell_script(call: &common::ObservedFunctionCall) -> Option<&str> {
    if call.function_id != "shell::exec" || !host_target(&call.arguments) {
        return None;
    }
    let shell = call
        .arguments
        .get("command")
        .and_then(Value::as_str)
        .and_then(|value| Path::new(value).file_name().and_then(OsStr::to_str))
        .is_some_and(|value| matches!(value, "sh" | "bash"));
    match call.arguments.get("args")?.as_array()?.as_slice() {
        [flag, script] if shell && flag.as_str() == Some("-c") => script.as_str(),
        _ => None,
    }
}

/// Whether one command of a shell script is `python3` with exactly these
/// arguments, quotes aside.
fn script_runs_python(script: &str, root: &Path, expected_args: &[&str]) -> bool {
    let script = script.replace(['\'', '"'], "");
    script.split([';', '&', '|', '\n']).any(|command| {
        let mut words = command.split_whitespace();
        let python = words
            .next()
            .and_then(|word| Path::new(word).file_name().and_then(OsStr::to_str))
            .is_some_and(|word| matches!(word, "python" | "python3"));
        // A redirection such as `2>&1` was cut off at its `&`: `2>` is no argument.
        let args: Vec<&str> = words.filter(|word| !word.contains(['<', '>'])).collect();
        python
            && args.len() == expected_args.len()
            && args.iter().zip(expected_args).all(|(observed, expected)| {
                if *expected == SOURCE_PATH {
                    workspace_path_matches(Some(observed), root, SOURCE_PATH)
                } else {
                    observed == expected
                }
            })
    })
}

/// What a script printed, unless it timed out. Its exit code says nothing
/// about one of its commands: it is the last command's.
fn scripted_output(result: &Value) -> Option<(&str, &str)> {
    let text = |field: &str| result.pointer(field).and_then(Value::as_str);
    (result
        .pointer("/details/timed_out")
        .and_then(Value::as_bool)
        != Some(true))
    .then(|| text("/details/stdout").zip(text("/details/stderr")))
    .flatten()
}

/// unittest's own verdict in what a script printed: the script's exit code is
/// that of its last command, not of the suite.
fn scripted_suite_passed(result: &Value) -> bool {
    scripted_output(result).is_some_and(|(stdout, stderr)| {
        let mut lines = stdout.lines().chain(stderr.lines()).map(str::trim);
        let ran = lines.clone().any(|line| line.starts_with("Ran "));
        let failed = lines.clone().any(|line| line.starts_with("FAILED"));
        ran && !failed && lines.any(|line| line == "OK")
    })
}

/// The demo's contract line among what a script printed.
fn scripted_demo_printed(result: &Value) -> bool {
    scripted_output(result)
        .is_some_and(|(stdout, _)| stdout.lines().any(|line| line.trim() == HOST_DEMO_STDOUT))
}

fn is_shell_python_call(
    call: &common::ObservedFunctionCall,
    root: &Path,
    expected_args: &[&str],
) -> bool {
    if call.function_id != "shell::exec" || !host_target(&call.arguments) {
        return false;
    }
    let python = call
        .arguments
        .get("command")
        .and_then(Value::as_str)
        .and_then(|value| Path::new(value).file_name().and_then(OsStr::to_str))
        .is_some_and(|value| matches!(value, "python" | "python3"));
    let args_match = call
        .arguments
        .get("args")
        .and_then(Value::as_array)
        .is_some_and(|args| {
            args.len() == expected_args.len()
                && args.iter().zip(expected_args).all(|(observed, expected)| {
                    observed.as_str().is_some_and(|observed| {
                        if *expected == SOURCE_PATH {
                            workspace_path_matches(Some(observed), root, SOURCE_PATH)
                        } else {
                            observed == *expected
                        }
                    })
                })
        });
    python && args_match
}

fn host_target(arguments: &Value) -> bool {
    arguments.get("target").is_none()
        || arguments.pointer("/target/kind").and_then(Value::as_str) == Some("host")
}

fn result_exit_code(result: &Value) -> Option<i64> {
    result.pointer("/details/exit_code").and_then(Value::as_i64)
}

fn workspace_path_matches(value: Option<&str>, root: &Path, expected: &str) -> bool {
    let Some(value) = value else {
        return false;
    };
    let path = Path::new(value);
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    normalize_workspace_path(&resolved) == normalize_workspace_path(&root.join(expected))
}

fn normalize_workspace_path(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => return None,
            Component::Normal(part) => normalized.push(part),
        }
    }
    Some(normalized)
}

fn successful_output_result(message: &Value, expected: &str) -> bool {
    result_exit_code(message) == Some(0)
        && message
            .pointer("/details/stdout")
            .and_then(Value::as_str)
            .is_some_and(|stdout| stdout.trim() == expected)
        && message
            .pointer("/details/stderr")
            .and_then(Value::as_str)
            .is_some_and(|stderr| stderr.trim().is_empty())
        && message
            .pointer("/details/timed_out")
            .and_then(Value::as_bool)
            != Some(true)
}

fn collect_files(root: &Path) -> Result<Vec<String>> {
    fn visit(root: &Path, directory: &Path, paths: &mut Vec<String>) -> Result<()> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            if metadata.file_type().is_symlink() {
                paths.push(format!(
                    "{}#symlink",
                    path.strip_prefix(root)?.to_string_lossy()
                ));
            } else if metadata.is_dir() {
                visit(root, &path, paths)?;
            } else if metadata.is_file() {
                paths.push(path.strip_prefix(root)?.to_string_lossy().into_owned());
            }
        }
        Ok(())
    }
    let mut paths = Vec::new();
    visit(root, root, &mut paths)?;
    paths.sort();
    Ok(paths)
}

fn is_ignored_python_artifact(path: &str) -> bool {
    path.split('/').any(|part| part == "__pycache__") || path.ends_with(".pyc")
}

fn remove_workspace(root: &Path) -> Result<()> {
    ensure_safe_workspace(root)?;
    let Ok(metadata) = fs::symlink_metadata(root) else {
        return Ok(());
    };
    if metadata.file_type().is_symlink() || metadata.is_file() {
        fs::remove_file(root)?;
    } else {
        fs::remove_dir_all(root)?;
    }
    Ok(())
}

fn ensure_safe_workspace(root: &Path) -> Result<()> {
    let parent = workspace_parent();
    if root.parent() != Some(parent.as_path()) {
        bail!(
            "refusing shell/coder workspace operation outside {}: {}",
            parent.display(),
            root.display()
        );
    }
    let Some(leaf) = root.file_name().and_then(OsStr::to_str) else {
        bail!("shell/coder workspace has no UTF-8 leaf");
    };
    if !leaf.starts_with("shell-coder-")
        || !leaf
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        bail!("unsafe shell/coder workspace leaf {leaf:?}");
    }
    Ok(())
}

fn workspace_parent() -> PathBuf {
    let base = std::env::var_os("HARNESS_E2E_RUN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let base = fs::canonicalize(&base).unwrap_or(base);
    base.join("scenario-workspaces")
}

fn workspace_root(run_id: &str) -> PathBuf {
    workspace_parent().join(format!("shell-coder-{}", suffix(run_id)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The prompt's evidence order, each shell run and read answered as the
    /// stack answers it, with the files read in one batch.
    fn reference_transcript() -> Value {
        let unittest = json!({
            "command": "python3",
            "args": ["-m", "unittest", "discover", "-s", "tests", "-p", "test_*.py"],
        });
        let read_all = json!({
            "function": "coder::read-file",
            "payload": { "paths": [SOURCE_PATH, PUBLIC_TEST_PATH, TASK_PATH] },
        });
        let calls = [
            ("coder::info", json!({}), None),
            (
                "agent_trigger",
                read_all,
                Some(
                    json!({ "results": [{ "success": true }, { "success": true }, { "success": true }] }),
                ),
            ),
            (
                "shell::exec",
                unittest.clone(),
                Some(json!({ "exit_code": 1 })),
            ),
            (
                "coder::create-file",
                json!({ "files": [{ "path": DIAGNOSIS_DRAFT_PATH, "content": "Revisions are not reconciled.\n" }] }),
                None,
            ),
            (
                "coder::update-file",
                json!({ "files": [{ "path": SOURCE_PATH, "ops": [{ "op": "replace" }] }] }),
                None,
            ),
            ("shell::exec", unittest, Some(json!({ "exit_code": 0 }))),
            (
                "coder::read-file",
                json!({ "path": SOURCE_PATH }),
                Some(json!({ "content": REFERENCE_SOURCE })),
            ),
            (
                "shell::exec",
                json!({ "command": "python3", "args": [SOURCE_PATH, "--demo"] }),
                Some(json!({ "exit_code": 0, "stdout": HOST_DEMO_STDOUT, "stderr": "" })),
            ),
            (
                "coder::move",
                json!({ "files": [{ "from": DIAGNOSIS_DRAFT_PATH, "to": DIAGNOSIS_PATH }] }),
                None,
            ),
        ];
        let mut messages = Vec::new();
        for (index, (function_id, arguments, details)) in calls.into_iter().enumerate() {
            let call_id = format!("call-{index}");
            // The stack records the result under the function it ran.
            let ran = arguments["function"]
                .as_str()
                .unwrap_or(function_id)
                .to_owned();
            messages.push(json!({ "message": { "role": "assistant", "content": [{
                "type": "function_call", "id": call_id, "function_id": function_id,
                "arguments": arguments,
            }] } }));
            if let Some(details) = details {
                messages.push(json!({ "message": {
                    "role": "function_result", "function_call_id": call_id,
                    "function_id": ran, "is_error": false, "details": details,
                } }));
            }
        }
        json!({ "messages": messages })
    }

    /// Scores one delivery in a fresh workspace with both surfaces exposed:
    /// the fixture untouched and no call, or `REFERENCE_SOURCE` delivered
    /// along the reference transcript.
    async fn evaluation_in_workspace(reference: bool) -> ObjectiveEvaluation {
        let run_id = uuid::Uuid::new_v4().simple().to_string();
        let root = workspace_root(&run_id);
        reset_fixture(&root, &load_fixture_assets().await.unwrap()).unwrap();
        let (transcript, response) = if reference {
            fs::write(root.join(SOURCE_PATH), REFERENCE_SOURCE).unwrap();
            fs::create_dir_all(root.join("evidence")).unwrap();
            fs::write(root.join(DIAGNOSIS_PATH), "Revisions are not reconciled.\n").unwrap();
            (
                reference_transcript(),
                "Red, then green; the demo prints the contract.",
            )
        } else {
            (json!({ "messages": [] }), "done")
        };
        let observation = ScenarioObservation::for_test(
            crate::scenarios::ScenarioId::ShellCoderSandbox,
            &run_id,
            transcript,
            response,
            Vec::new(),
        );
        let evaluation = evaluate_workspace(&observation, &run_id, true, true).await;
        remove_workspace(&root).unwrap();
        evaluation.unwrap()
    }

    /// The null delivery and the reference one, in their own workspaces.
    pub(crate) async fn controls() -> [ObjectiveEvaluation; 2] {
        [
            evaluation_in_workspace(false).await,
            evaluation_in_workspace(true).await,
        ]
    }

    #[test]
    fn host_only_case_has_a_stable_identity_and_cohort() {
        let materialized = crate::scenarios::ScenarioId::ShellCoderSandbox
            .materialize("catalog", CANONICAL_SEED)
            .unwrap();
        let rotated = crate::scenarios::ScenarioId::ShellCoderSandbox
            .materialize("catalog", 7)
            .unwrap();
        assert_eq!(materialized.case.seed, CANONICAL_SEED);
        assert_eq!(rotated.case.case_id, materialized.case.case_id);
        assert_eq!(
            crate::scenarios::ScenarioId::ShellCoderSandbox.canonical_seed(),
            CANONICAL_SEED
        );
        assert_eq!(
            materialized.case.inputs["difficulty_profile"],
            DIFFICULTY_PROFILE
        );
        assert_eq!(
            materialized.case.inputs["fixture_repository"],
            FIXTURE_REPOSITORY
        );
        assert_eq!(
            materialized.case.inputs["fixture_revision"],
            FIXTURE_REVISION
        );
        assert_eq!(materialized.case.inputs["fixture_subtree"], FIXTURE_SUBTREE);
        assert_eq!(
            materialized.case.inputs["fixture_manifest_sha256"],
            FIXTURE_MANIFEST_SHA256
        );
        assert!(!materialized
            .case
            .inputs
            .as_object()
            .unwrap()
            .contains_key("sandbox_resources"));
        assert!(!materialized
            .case
            .required_capabilities
            .iter()
            .any(|capability| capability.as_str() == "iii::sandbox"));
        assert!(!materialized.spec.prompt.contains("sandbox"));
        assert_eq!(
            ASSESSMENTS
                .iter()
                .map(|assessment| u16::from(assessment.weight()))
                .sum::<u16>(),
            100
        );
    }

    #[tokio::test]
    async fn reference_passes_hidden_runner_probe_and_demo() {
        let temporary = tempfile::tempdir().unwrap();
        fs::create_dir_all(temporary.path().join("src")).unwrap();
        fs::write(temporary.path().join(SOURCE_PATH), REFERENCE_SOURCE).unwrap();
        let hidden = run_hidden_probe(temporary.path()).await.unwrap();
        let demo = run_python(temporary.path(), &[SOURCE_PATH, "--demo"])
            .await
            .unwrap();
        assert!(hidden.passed, "{:?}", hidden.checks);
        assert!(demo.success, "{}", demo.stderr);
        assert_eq!(demo.stdout.trim(), HOST_DEMO_STDOUT);
    }

    #[tokio::test]
    async fn embedded_fixture_is_valid_and_starts_red() {
        let assets = load_fixture_assets().await.unwrap();
        let temporary = tempfile::tempdir().unwrap();
        write_fixture(temporary.path(), &assets).unwrap();

        assert!(!run_public_tests(temporary.path()).await.unwrap().success);
        assert!(!run_hidden_probe(temporary.path()).await.unwrap().passed);
    }

    #[test]
    fn fixture_manifest_is_path_and_content_bound() {
        let temporary = tempfile::tempdir().unwrap();
        fs::create_dir_all(temporary.path().join("src")).unwrap();
        fs::create_dir_all(temporary.path().join("tests")).unwrap();
        fs::write(temporary.path().join(TASK_PATH), "task\n").unwrap();
        fs::write(temporary.path().join(SOURCE_PATH), "source\n").unwrap();
        fs::write(temporary.path().join(PUBLIC_TEST_PATH), "tests\n").unwrap();

        assert_eq!(
            compute_fixture_manifest_sha256(temporary.path()).unwrap(),
            "sha256:406b314a5efd07a62e4ab3b51bdc54a88c4d9bef0c592b7d63e56ebe85ea3682"
        );
    }

    /// The read as agents make it: one `agent_trigger` naming every file,
    /// and its result as the stack records it, one entry per file.
    fn read_files(paths: Value, is_error: bool, entries: Value) -> Value {
        json!({ "messages": [
            { "message": { "role": "assistant", "content": [{
                "type": "function_call", "id": "call-read", "function_id": "agent_trigger",
                "arguments": { "function": "coder::read-file", "payload": { "paths": paths } },
            }] } },
            { "message": {
                "role": "function_result", "function_call_id": "call-read",
                "function_id": "coder::read-file", "is_error": is_error,
                "details": { "results": entries },
            } },
        ] })
    }

    /// A file first read after the first production edit informed nothing
    /// the edit did: the reads earn their points only all before it.
    #[test]
    fn reads_after_the_first_edit_are_no_investigation() {
        let root = PathBuf::from("/tmp/scenario-workspaces/shell-coder-test");
        let batch = |id: &str, paths: &[&str]| {
            let entries = vec![json!({ "success": true, "content": "" }); paths.len()];
            vec![
                json!({ "message": { "role": "assistant", "content": [{
                    "type": "function_call", "id": id, "function_id": "coder::read-file",
                    "arguments": { "paths": paths },
                }] } }),
                json!({ "message": {
                    "role": "function_result", "function_call_id": id,
                    "function_id": "coder::read-file", "is_error": false,
                    "details": { "results": entries },
                } }),
            ]
        };
        let edit = json!({ "message": { "role": "assistant", "content": [{
            "type": "function_call", "id": "call-edit", "function_id": "coder::update-file",
            "arguments": { "files": [{ "path": SOURCE_PATH, "ops": [{ "op": "replace" }] }] },
        }] } });
        let points = |messages: Vec<Value>| {
            let observation = ScenarioObservation::for_test(
                crate::scenarios::ScenarioId::ShellCoderSandbox,
                "test",
                json!({ "messages": messages }),
                "",
                Vec::new(),
            );
            workflow_audit(&observation, &root).investigation_points()
        };
        let mut first = batch("early", &[SOURCE_PATH, PUBLIC_TEST_PATH, TASK_PATH]);
        first.push(edit.clone());
        assert_eq!(points(first), 8);
        let mut late = batch("early", &[SOURCE_PATH, TASK_PATH]);
        late.push(edit);
        late.extend(batch("late", &[PUBLIC_TEST_PATH]));
        assert_eq!(points(late), 0);
    }

    #[test]
    fn a_batch_read_inspects_every_file_it_names() {
        let root = PathBuf::from("/tmp/scenario-workspaces/shell-coder-test");
        let observation = |transcript| {
            ScenarioObservation::for_test(
                crate::scenarios::ScenarioId::ShellCoderSandbox,
                "test",
                transcript,
                "",
                Vec::new(),
            )
        };
        let all = json!([
            SOURCE_PATH,
            { "path": root.join(PUBLIC_TEST_PATH), "line_from": 1, "line_to": 80 },
            TASK_PATH,
        ]);
        let ok = json!({ "success": true, "content": "" });
        let three = json!([ok, ok, ok]);
        let batch = observation(read_files(all.clone(), false, three.clone()));
        let audit = workflow_audit(&batch, &root);
        assert_eq!(
            (audit.source_read, audit.tests_read, audit.task_read),
            (Some(0), Some(0), Some(0))
        );
        assert_eq!(audit.investigation_points(), 8);

        // A batch that leaves out the tests, only stats them, fails, or
        // answers their entry with an error, did not inspect them.
        let denied = json!({ "success": false, "error": { "code": "C211" } });
        let errored = json!({ "success": true, "error": { "code": "C500" } });
        for (paths, is_error, entries) in [
            (all.clone(), false, json!([ok, errored, ok])),
            (json!([SOURCE_PATH, TASK_PATH]), false, json!([ok, ok])),
            (
                json!([SOURCE_PATH, { "path": PUBLIC_TEST_PATH, "stat": true }, TASK_PATH]),
                false,
                three.clone(),
            ),
            (all.clone(), true, Value::Null),
            (all, false, json!([ok, denied, ok])),
        ] {
            let audit = workflow_audit(&observation(read_files(paths, is_error, entries)), &root);
            assert_eq!(audit.tests_read, None);
            assert_eq!(audit.investigation_points(), 0);
        }

        let single = common::ObservedFunctionCall {
            function_id: "coder::read-file".to_string(),
            arguments: json!({ "path": PUBLIC_TEST_PATH }),
        };
        let answered = json!({ "details": { "content": "" } });
        assert!(is_coder_read(&single, &answered, &root, PUBLIC_TEST_PATH));
        assert!(!is_coder_read(&single, &answered, &root, SOURCE_PATH));
        let stat = common::ObservedFunctionCall {
            function_id: "coder::read-file".to_string(),
            arguments: json!({ "path": PUBLIC_TEST_PATH, "stat": true }),
        };
        assert!(!is_coder_read(&stat, &answered, &root, PUBLIC_TEST_PATH));
    }

    /// The final read follows the last edit, the demo follows the green run,
    /// and both precede the move; the prompt gives the three no order of their own.
    #[test]
    fn the_final_read_follows_the_last_edit_and_the_demo_follows_green() {
        let root = PathBuf::from("/tmp/scenario-workspaces/shell-coder-test");
        let audit = |messages: Vec<Value>| {
            let observation = ScenarioObservation::for_test(
                crate::scenarios::ScenarioId::ShellCoderSandbox,
                "test",
                json!({ "messages": messages }),
                "",
                Vec::new(),
            );
            workflow_audit(&observation, &root)
        };
        let ordered = |messages: Vec<Value>| audit(messages).evidence_ordered;
        // info, read (2), red (2), create, edit, green (2), read (2), demo (2), move.
        let reference = reference_transcript()["messages"]
            .as_array()
            .unwrap()
            .clone();
        assert!(ordered(reference.clone()));

        // The demo, then the read.
        let mut demo_first = reference.clone();
        demo_first[9..13].rotate_left(2);
        assert!(ordered(demo_first));

        // A read between two edits, then the prompted read after green.
        let mut reread = reference.clone();
        reread.splice(
            7..7,
            [
                json!({ "message": { "role": "assistant", "content": [{
                    "type": "function_call", "id": "call-mid", "function_id": "coder::read-file",
                    "arguments": { "path": SOURCE_PATH, "numbered": true },
                }] } }),
                json!({ "message": {
                    "role": "function_result", "function_call_id": "call-mid",
                    "function_id": "coder::read-file", "is_error": false,
                    "details": { "content": "" },
                } }),
                reference[6].clone(),
            ],
        );
        assert!(ordered(reread.clone()));
        // Only the read between the edits: it saw no final source.
        reread.drain(12..14);
        assert!(!ordered(reread));

        // k42-kit-2: read, rerun and demo in one message after the only edit.
        let mut batched = reference.clone();
        let calls: Vec<Value> = [9, 7, 11]
            .iter()
            .map(|&index| reference[index]["message"]["content"][0].clone())
            .collect();
        batched.splice(
            7..13,
            [json!({ "message": { "role": "assistant", "content": calls } })]
                .into_iter()
                .chain([10, 8, 12].map(|index| reference[index].clone())),
        );
        assert!(ordered(batched));

        // CI run 51064233688: the rerun, the demo and the read in one `fp::batch`.
        // `carried` are the entries of the calls the batch holds; one with no
        // result of its own answers with an empty one.
        let batch = |carried: &[usize]| {
            let (calls, results): (Vec<_>, Vec<_>) = carried
                .iter()
                .map(|&index| {
                    let call = &reference[index]["message"]["content"][0];
                    let answer = &reference[index + 1]["message"];
                    let details = match answer["role"] == "function_result" {
                        true => answer["details"].clone(),
                        false => json!({}),
                    };
                    let function = &call["function_id"];
                    (
                        json!({ "function": function, "payload": call["arguments"] }),
                        json!({ "function": function, "status": "ok", "result": details }),
                    )
                })
                .unzip();
            [
                json!({ "message": { "role": "assistant", "content": [{
                    "type": "function_call", "id": "call-batch", "function_id": "agent_call",
                    "arguments": { "function": "fp::batch", "payload": { "calls": calls } },
                }] } }),
                json!({ "message": {
                    "role": "function_result", "function_call_id": "call-batch",
                    "function_id": "fp::batch", "is_error": false,
                    "details": { "ok": true, "results": results },
                } }),
            ]
        };
        let viewed = |messages: Vec<Value>| {
            let view = common::unbatched(&json!({ "messages": messages }));
            view["messages"].as_array().unwrap().clone()
        };
        let mut one_batch = reference.clone();
        one_batch.splice(7..13, batch(&[7, 11, 9]));
        // As the stack records it, the batch is one call to `fp::batch`.
        assert!(!ordered(one_batch.clone()));
        assert!(ordered(viewed(one_batch)));
        // A batch may run its calls at once, so the demo listed first ran no earlier.
        let mut demo_listed_first = reference.clone();
        demo_listed_first.splice(7..13, batch(&[11, 7, 9]));
        assert!(ordered(viewed(demo_listed_first)));
        // Nor is a read known to follow an edit of the same batch.
        let mut read_beside_the_edit = reference.clone();
        read_beside_the_edit.drain(9..11);
        read_beside_the_edit.splice(6..7, batch(&[6, 9]));
        assert!(!ordered(viewed(read_beside_the_edit)));
        // The suite fails before the first edit, so a green run beside it ran
        // after it; the evidence order still takes none between the two.
        let mut green_beside_the_edit = reference.clone();
        green_beside_the_edit.splice(6..9, batch(&[6, 7]));
        let audited = audit(viewed(green_beside_the_edit));
        assert!(audited.green_public.is_some() && !audited.evidence_ordered);

        // No read after the last edit, or the demo after the move, is out of order.
        let mut unread = reference.clone();
        unread.drain(9..11);
        assert!(!ordered(unread));
        let mut demo_last = reference.clone();
        demo_last[11..14].rotate_left(2);
        assert!(!ordered(demo_last));
        // So is the demo before green, or the read after the move.
        let mut demo_early = reference.clone();
        demo_early[7..13].rotate_right(2);
        assert!(!ordered(demo_early));
        let mut read_last = reference.clone();
        read_last[9..14].rotate_left(2);
        assert!(!ordered(read_last));

        // An edit after the green run leaves green, read and demo stale, in either order.
        let mut stale = reference.clone();
        stale.insert(13, reference[6].clone());
        assert!(!ordered(stale.clone()));
        stale[9..13].rotate_left(2);
        assert!(!ordered(stale.clone()));
        // Verifying again after that edit restores the order.
        stale.splice(14..14, reference[7..13].iter().cloned());
        assert!(ordered(stale));
        // An edit the worker refused changed nothing.
        let mut refused = reference.clone();
        refused.splice(
            13..13,
            [
                json!({ "message": { "role": "assistant", "content": [{
                    "type": "function_call", "id": "call-refused", "function_id": "coder::update-file",
                    "arguments": reference[6]["message"]["content"][0]["arguments"],
                }] } }),
                json!({ "message": {
                    "role": "function_result", "function_call_id": "call-refused",
                    "function_id": "coder::update-file", "is_error": true,
                } }),
            ],
        );
        assert!(ordered(refused));
    }

    #[test]
    fn a_suite_and_a_demo_run_through_a_shell_are_the_green_run_and_the_demo() {
        let root = PathBuf::from("/tmp/scenario-workspaces/shell-coder-test");
        let audit = |messages: Vec<Value>| {
            let observation = ScenarioObservation::for_test(
                crate::scenarios::ScenarioId::ShellCoderSandbox,
                "test",
                json!({ "messages": messages }),
                "",
                Vec::new(),
            );
            workflow_audit(&observation, &root)
        };
        let shell = |id: &str, command: &str, script: &str, stdout: &str, stderr: &str| {
            [
                json!({ "message": { "role": "assistant", "content": [{
                    "type": "function_call", "id": id, "function_id": "shell::exec",
                    "arguments": { "command": command, "args": ["-c", script] },
                }] } }),
                json!({ "message": {
                    "role": "function_result", "function_call_id": id,
                    "function_id": "shell::exec", "is_error": false,
                    "details": { "exit_code": 0, "stdout": stdout, "stderr": stderr },
                } }),
            ]
        };
        const SUITE: &str = ".....\n----------------------------------------------------------------------\nRan 5 tests in 0.000s\n\nOK\n";
        // info, read (2), red (2), create, edit, green (2), read (2), demo (2), move.
        let reference = reference_transcript()["messages"]
            .as_array()
            .unwrap()
            .clone();

        // Execution of 0.24.8, round 11: one bash call after the edit, then the read.
        let mut both = reference.clone();
        both.splice(11..13, []);
        both.splice(
            7..9,
            shell(
                "both",
                "bash",
                "python3 -m unittest discover -s tests -p 'test_*.py' 2>&1; echo \"SUITE_EXIT=$?\"; echo '--- demo ---'; python3 src/reconcile.py --demo; echo \"DEMO_EXIT=$?\"",
                &format!("{SUITE}SUITE_EXIT=0\n--- demo ---\n{HOST_DEMO_STDOUT}\nDEMO_EXIT=0\n"),
                "",
            ),
        );
        let audited = audit(both);
        assert!(audited.green_public.is_some() && audited.host_demo.is_some());
        assert!(audited.evidence_ordered);

        // Round 10: the read came before that one call but after the edit, so it read the final source.
        let mut read_first = reference.clone();
        read_first.splice(11..13, []);
        read_first.splice(7..9, []);
        read_first.splice(
            9..9,
            shell(
                "both",
                "sh",
                "python3 -m unittest discover -s tests -p 'test_*.py'; echo '--- demo ---'; python3 src/reconcile.py --demo",
                &format!("--- demo ---\n{HOST_DEMO_STDOUT}\n"),
                SUITE,
            ),
        );
        let audited = audit(read_first);
        assert!(audited.green_public.is_some() && audited.host_demo.is_some());
        assert!(audited.evidence_ordered);

        // The script's exit code is its last command's: a `git status` outside a
        // repository after a green suite and the demo takes neither away.
        let mut trailing = reference.clone();
        trailing.splice(11..13, []);
        trailing.splice(
            7..9,
            shell(
                "trailing",
                "sh",
                "python3 -m unittest discover -s tests -p 'test_*.py'; python3 src/reconcile.py --demo; git status --short",
                &format!("{HOST_DEMO_STDOUT}\n"),
                SUITE,
            ),
        );
        trailing[8]["message"]["details"]["exit_code"] = json!(128);
        let audited = audit(trailing);
        assert!(audited.green_public.is_some() && audited.host_demo.is_some());

        // A suite that failed inside the script is no green run, whatever the script exits with.
        let mut failed = reference.clone();
        failed.splice(
            7..9,
            shell(
                "failed",
                "sh",
                "python3 -m unittest discover -s tests -p 'test_*.py'; true",
                "",
                "F....\nRan 5 tests in 0.000s\n\nFAILED (failures=1)\n",
            ),
        );
        assert!(audit(failed).green_public.is_none());

        // A script that never runs the suite or the demo is neither, whatever it prints.
        let mut echoed = reference.clone();
        echoed.splice(11..13, []);
        echoed.splice(
            7..9,
            shell(
                "echoed",
                "sh",
                &format!("echo 'Ran 5 tests'; echo OK; echo '{HOST_DEMO_STDOUT}'"),
                &format!("Ran 5 tests\nOK\n{HOST_DEMO_STDOUT}\n"),
                "",
            ),
        );
        let audited = audit(echoed);
        assert!(audited.green_public.is_none() && audited.host_demo.is_none());

        // The baseline is prompted as an exact command: a script is not it.
        let mut baseline = reference;
        baseline.splice(
            3..5,
            shell(
                "red",
                "sh",
                "python3 -m unittest discover -s tests -p 'test_*.py'",
                "",
                "F....\nRan 5 tests in 0.000s\n\nFAILED (failures=4)\n",
            ),
        );
        assert!(audit(baseline).red_baseline.is_none());
    }

    /// The rerun may add `-v` or `-q` and nothing else; the baseline stays exact.
    #[test]
    fn a_rerun_that_only_adds_a_verbosity_flag_is_the_green_run() {
        let root = PathBuf::from("/tmp/scenario-workspaces/shell-coder-test");
        let audit = |messages: Vec<Value>| {
            let observation = ScenarioObservation::for_test(
                crate::scenarios::ScenarioId::ShellCoderSandbox,
                "test",
                json!({ "messages": messages }),
                "",
                Vec::new(),
            );
            workflow_audit(&observation, &root)
        };
        // info, read (2), red (2), create, edit, green (2), read (2), demo (2), move.
        let reference = reference_transcript()["messages"]
            .as_array()
            .unwrap()
            .clone();
        let with_args = |index: usize, extra: &[&str]| {
            let mut messages = reference.clone();
            let args = &mut messages[index]["message"]["content"][0]["arguments"]["args"];
            args.as_array_mut()
                .unwrap()
                .extend(extra.iter().map(|arg| json!(arg)));
            messages
        };
        for flag in ["-v", "-q"] {
            let audited = audit(with_args(7, &[flag]));
            assert!(
                audited.green_public.is_some() && audited.evidence_ordered,
                "{flag}"
            );
        }
        assert!(audit(with_args(7, &["-v", "-k", "conflict"]))
            .green_public
            .is_none());
        let mut python_verbose = reference.clone();
        let args = &mut python_verbose[7]["message"]["content"][0]["arguments"]["args"];
        args.as_array_mut().unwrap().insert(0, json!("-v"));
        assert!(audit(python_verbose).green_public.is_none());
        assert!(audit(with_args(3, &["-v"])).red_baseline.is_none());
    }

    #[test]
    fn a_flat_single_file_create_is_the_diagnosis_draft() {
        let root = PathBuf::from("/tmp/scenario-workspaces/shell-coder-test");
        let creates = |arguments: Value| {
            let call = common::ObservedFunctionCall {
                function_id: "coder::create-file".to_string(),
                arguments,
            };
            is_coder_create(&call, &root, DIAGNOSIS_DRAFT_PATH)
        };
        let draft = root.join(DIAGNOSIS_DRAFT_PATH);
        assert!(creates(
            json!({ "path": draft, "content": "# Diagnosis\n" })
        ));
        assert!(creates(
            json!({ "files": [{ "path": draft, "content": "# Diagnosis\n" }] })
        ));
        for wrong in [
            json!({ "path": draft, "content": " \n" }),
            json!({ "path": root.join(DIAGNOSIS_PATH), "content": "# Diagnosis\n" }),
            json!({ "files": [], "path": draft, "content": "# Diagnosis\n" }),
            json!({ "files": [
                { "path": draft, "content": "# Diagnosis\n" },
                { "path": "notes.md", "content": "more\n" },
            ] }),
        ] {
            assert!(!creates(wrong));
        }
    }

    #[test]
    fn workspace_paths_reject_parent_traversal() {
        let root = Path::new("/tmp/workspace");
        assert!(workspace_path_matches(Some(SOURCE_PATH), root, SOURCE_PATH));
        assert!(!workspace_path_matches(
            Some("../reconcile.py"),
            root,
            SOURCE_PATH
        ));
    }

    #[test]
    fn shell_evidence_requires_every_argument_to_be_a_string() {
        let root = PathBuf::from("/tmp/scenario-workspaces/shell-coder-test");
        let exact = common::ObservedFunctionCall {
            function_id: "shell::exec".to_string(),
            arguments: json!({
                "command": "python3",
                "args": ["-m", "unittest", "discover", "-s", "tests", "-p", "test_*.py"]
            }),
        };
        assert!(is_public_test_call(&exact, &root));

        let malformed = common::ObservedFunctionCall {
            function_id: "shell::exec".to_string(),
            arguments: json!({
                "command": "python3",
                "args": ["-m", "unittest", "discover", "-s", "tests", "-p", 42]
            }),
        };
        assert!(!is_public_test_call(&malformed, &root));
    }
}
