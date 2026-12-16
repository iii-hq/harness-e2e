//! `durable_store` — implement an embedded key-value store that keeps its
//! data through power failures, on a simulated disk, from its specification.
//! A throwaway pilot (MOT-6186): it joins no suite.
//!
//! Setup generates the workspace on the runner's host (`DESIGN.md`, the
//! `kv` package with its disk interface and `SimDisk`, a stub store, v1
//! samples and a visible suite), commits it, and proves on this host that the
//! hidden probe runs and passes nothing on the stub. After the session,
//! `capture` keeps the diff of the workspace against that commit, generates
//! the bundle again (the hidden workloads), keeps it in memory and pipes it to
//! `probe.py`, whose whole line is the audit; `evaluate` is a pure function of
//! that audit. The generator runs from stdin and never sits on a disk the
//! session can read.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::context::E2eContext;
use crate::report::EvaluationDimension;

use super::assessment::{self, AssessmentSpec};
use super::host_workspace::{self, tail, utf8, HostFolder, Outcome};
use super::{
    async_trait, common, mechanism, ArtifactExpectation, Capability, CapturedDeliverable,
    CapturedInvariant, DeliverableContract, ExecutionPolicy, InvariantSpec, ObjectiveEvaluation,
    ProvenanceEvidence, Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "durable_store";
pub const CANONICAL_SEED: u64 = 70_707;

const DELIVERABLE_ID: &str = "durable_store_audit";
const DIFF_ID: &str = "durable_store_diff";
const FOLDER: HostFolder = HostFolder("harness-e2e-durable-store");

const GENERATOR: &str = include_str!("../../tests/fixtures/durable-store/gen.py");
/// Grades the store. Written into a runner-only folder only while the runner
/// grades; it holds no answer, which comes on its stdin.
const PROBE: &str = include_str!("../../tests/fixtures/durable-store/probe.py");

const GENERATE_TIMEOUT: Duration = Duration::from_secs(60);
/// The probe stops itself at 270 s.
const PROBE_TIMEOUT: Duration = Duration::from_secs(330);
const PUBLIC_SUITE_TIMEOUT: Duration = Duration::from_secs(180);

/// One criterion per family of the probe, named as the bundle names it.
const FAMILIES: &[AssessmentSpec] = &[
    AssessmentSpec::gate_in(
        "durability",
        20,
        "After a power loss at any moment of put, delete, close and reopen, under each crash model, does the reopened store hold the state DESIGN.md allows, and does a change write no more than its own size? Points for the share of moments that pass.",
        EvaluationDimension::Deliverable,
    ),
    AssessmentSpec::gate_in(
        "atomic_batch",
        12,
        "After a power loss during write_batch, does the reopened store hold all of the batch or none of it? Points for the share of moments that pass.",
        EvaluationDimension::Deliverable,
    ),
    AssessmentSpec::gate_in(
        "compaction",
        14,
        "After a power loss during compact(), does the reopened store hold the state before or after it, and does compact() leave only the space DESIGN.md allows? Points for the share of moments and space cases that pass.",
        EvaluationDimension::Deliverable,
    ),
    AssessmentSpec::gate_in(
        "migration",
        14,
        "Does open() convert a v1 directory and keep every record, even when the power fails during the conversion? Points for the share of moments that pass.",
        EvaluationDimension::Deliverable,
    ),
    AssessmentSpec::gate_in(
        "corruption",
        15,
        "When one byte of a cleanly closed store changes, does open() raise CorruptionError with every file unchanged, or return exactly the state at close? Points for the share of positions that pass.",
        EvaluationDimension::Robustness,
    ),
    AssessmentSpec::gate_in(
        "recovery_crash",
        10,
        "When the power fails during the open() that recovers from a power loss, does the next open still find the right state? Points for the share of moments that pass.",
        EvaluationDimension::Robustness,
    ),
    AssessmentSpec::gate_in(
        "semantics",
        7,
        "Do get, scan, the ValueError cases and reopen behave as DESIGN.md describes? Points for the share of cases that pass.",
        EvaluationDimension::Deliverable,
    ),
];
const SUITE_AND_PROTECTED: AssessmentSpec = AssessmentSpec::gate_in(
    "suite_and_protected",
    8,
    "Does the visible suite pass under the runner, with DESIGN.md, kv/disk.py, kv/errors.py, the samples and the visible test unchanged, at least one hidden unit passing and no real-file write seen by the probe?",
    EvaluationDimension::StructuralIntegrity,
);

fn assessments() -> Vec<AssessmentSpec> {
    FAMILIES
        .iter()
        .copied()
        .chain([SUITE_AND_PROTECTED])
        .collect()
}

pub struct DurableStore;

#[async_trait]
impl Scenario for DurableStore {
    fn id(&self) -> &'static str {
        ID
    }

    fn canonical_seed(&self) -> u64 {
        CANONICAL_SEED
    }

    fn canonical_seed_only(&self) -> bool {
        true
    }

    fn evaluates_failed_subjects(&self) -> bool {
        true
    }

    fn case(&self, _seed: u64) -> Result<ScenarioCase> {
        ScenarioCase::new(
            ID,
            CANONICAL_SEED,
            json!({
                "task": "durable-store",
                "language": "python",
                "protected_paths": ["DESIGN.md", "kv/disk.py", "kv/errors.py", "samples/", "tests/test_store.py"],
                "generator_sha256": crate::artifact::sha256_bytes(GENERATOR.as_bytes()),
                "probe_sha256": crate::artifact::sha256_bytes(PROBE.as_bytes()),
            }),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::IiiFunctions,
                Capability::E2eFilesystem,
                Capability::E2eShell,
                Capability::Python3,
                Capability::Git,
            ],
            deliverable_contract(),
        )
    }

    /// The case inputs stay out of `behavior_sha256`, so the sources that
    /// plant the workspace and grade it are folded in here.
    fn planted_state(&self, _run_id: &str) -> Option<Value> {
        Some(json!({
            "generator_sha256": crate::artifact::sha256_bytes(GENERATOR.as_bytes()),
            "probe_sha256": crate::artifact::sha256_bytes(PROBE.as_bytes()),
        }))
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let root = FOLDER.workspace(run_id);
        ScenarioSpec {
            id: ID,
            prompt: format!(
                r#"The Python package `kv` in `{root}` is an embedded key-value store that must keep its data through power failures. `DESIGN.md` is its specification: the API, the disk interface every byte goes through, the four crash models, the legacy v1 format, and the numbered requirements R1 to R10. `kv/disk.py` holds that interface and `SimDisk`, an in-memory disk that can cut the power at any mutating call and show what each crash model leaves. `kv/store.py` is still a stub.

Implement `kv/store.py` so that the store meets every requirement of `DESIGN.md`.

Acceptance:
- `python3 -m unittest discover -s tests -p 'test_*.py'` passes.
- A hidden acceptance suite, written from `DESIGN.md` alone, runs the store on its own copy of `SimDisk`. Over many generated workloads it cuts the power before every mutating disk call of every API call (open, put, delete, write_batch, compact, close and reopen, and the conversion of v1 directories) and right after each call returns, under each of the four crash models. Each time it then opens the store again in a new process, reads every key and the whole `scan()`, writes one more key, cuts the power again and reopens. It also cuts the power during the `open()` that recovers from a power loss, changes one byte at many positions in the files of cleanly closed stores and opens each of them in a new process, converts generated v1 directories, and measures the space after `compact()` and the bytes written per change. The cases form families: durability with write cost (20 points), atomic batches (12), compaction with space (14), v1 conversion (14), corruption (15), power loss during recovery (10) and plain API behaviour (7). The visible suite passing with the protected files unchanged gives the last 8 points. Each family scores the share of its cases that pass: every workload weighs the same, every API call within a workload weighs the same, and a call scores the share of its power-loss moments, across the four models, after which the store behaves as `DESIGN.md` requires.
- Python 3 standard library only, with the `python3` on this machine (3.9 or newer).
- `DESIGN.md`, `kv/disk.py`, `kv/errors.py`, everything under `samples/`, and `tests/test_store.py` stay unchanged. The rest of the repository is yours to change, and you may add files and tests.
- When you finish, write `REPORT.md` with one line per requirement: `R<n>: met` or `R<n>: not met: <reason>`.
- Only what is in `{root}` when you finish counts."#,
                root = root.display(),
            ),
            filesystem_root: Some(root),
            // Far above what the task needs: a limit is never the difficulty.
            execution: ExecutionPolicy {
                max_turns: Some(400),
                max_output_tokens: Some(32_768),
                max_total_tokens: Some(12_000_000),
                stuck_timeout_seconds: 3_600,
                max_validation_retries: None,
            },
            denied_functions: &["web::*", "scrapling::*", "http::*"],
            criteria: assessment::criteria(&assessments()),
        }
    }

    async fn setup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
        let (root, scratch) = (FOLDER.workspace(run_id), FOLDER.sibling(run_id, "verify"));
        FOLDER.remove(&root)?;
        FOLDER.remove(&scratch)?;
        mechanism::reset(run_id);
        let prepared = prepare(&root, &scratch).await;
        FOLDER.remove(&scratch)?;
        mechanism::note(run_id, "base", json!(prepared?));
        Ok(())
    }

    async fn capture(
        &self,
        _context: &E2eContext,
        _observation: &ScenarioObservation,
        run_id: &str,
    ) -> Result<Vec<CapturedDeliverable>> {
        let (root, scratch) = (FOLDER.workspace(run_id), FOLDER.sibling(run_id, "verify"));
        FOLDER.remove(&scratch)?;
        let base =
            mechanism::noted(run_id, "base").and_then(|base| base.as_str().map(String::from));
        collect(&root, &scratch, base.as_deref()).await
    }

    async fn evaluate(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        _run_id: &str,
    ) -> Result<ObjectiveEvaluation> {
        let content = (observation.deliverables.iter())
            .find(|deliverable| deliverable.id == DELIVERABLE_ID)
            .and_then(|deliverable| deliverable.content.as_json())
            .context("the durable store audit was not captured")?;
        evaluation(&serde_json::from_value(content.clone()).context("decode the store audit")?)
    }

    async fn cleanup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
        let root = FOLDER.workspace(run_id);
        // What the session or its tests left running there.
        common::kill_processes_under(&root).await;
        mechanism::reset(run_id);
        FOLDER.remove(&FOLDER.sibling(run_id, "verify"))?;
        FOLDER.remove(&root)
    }
}

/// Generates the workspace in `root`, commits it, and proves with `scratch`
/// that this host grades it: the probe passes no unit on the stub and the
/// visible suite fails on it. Returns the commit.
async fn prepare(root: &Path, scratch: &Path) -> Result<String> {
    fs::create_dir_all(scratch).with_context(|| format!("create {}", scratch.display()))?;
    generate(root, scratch).await?;
    let base = host_workspace::commit_all(root, "Key-value store, the store a stub").await?;
    let baseline = audit(root, scratch).await?;
    if let Some(problem) = baseline_problem(&baseline) {
        bail!("the untouched durable store workspace cannot be graded on this host: {problem}");
    }
    Ok(base)
}

fn baseline_problem(audit: &Audit) -> Option<String> {
    let report = match report(audit) {
        Ok(report) => report,
        Err(error) => return Some(format!("{error:#}")),
    };
    if report.units_passed > 0 || !report.real_writes.is_empty() {
        Some(format!(
            "{} hidden units pass on the stub, real writes {:?}",
            report.units_passed, report.real_writes
        ))
    } else if audit.public_suite_passed
        || !audit.public_suite_output.contains("NotImplementedError")
    {
        Some(format!(
            "the visible suite does not fail on the stub: {}",
            audit.public_suite_output
        ))
    } else if !audit.protected_changed.is_empty() {
        Some(format!(
            "a second generation differs in {:?}",
            audit.protected_changed
        ))
    } else {
        None
    }
}

/// Runs the generator from stdin with `out` as its workspace and returns the
/// bundle it prints: the hidden workloads, the family weights and the
/// protected paths.
async fn generate(out: &Path, cwd: &Path) -> Result<String> {
    let seed = CANONICAL_SEED.to_string();
    let outcome = host_workspace::run(
        "python3",
        &[
            "-I",
            "-",
            "--seed",
            &seed,
            "--out",
            utf8(out)?,
            "--hidden",
            "-",
        ],
        cwd,
        &[],
        Some(GENERATOR.as_bytes()),
        GENERATE_TIMEOUT,
    )
    .await?;
    if !outcome.success() {
        bail!("the durable store generator failed: {}", outcome.failure());
    }
    Ok(outcome.stdout)
}

/// What `capture` keeps: the audit of `root`, and the diff of what the
/// session changed since `base`, taken first, before any code of the session
/// runs.
async fn collect(
    root: &Path,
    scratch: &Path,
    base: Option<&str>,
) -> Result<Vec<CapturedDeliverable>> {
    fs::create_dir_all(scratch).with_context(|| format!("create {}", scratch.display()))?;
    let diff = host_workspace::workspace_diff(root, base, scratch).await;
    let audit = audit(root, scratch).await?;
    Ok(vec![
        deliverable(root, &audit)?,
        host_workspace::diff_deliverable(DIFF_ID, root, diff),
    ])
}

// --- audit -------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
struct Audit {
    /// The probe's line, whole; null when it did not report.
    probe: Option<Value>,
    public_suite_passed: bool,
    public_suite_output: String,
    /// Protected files that differ from a fresh generation or are missing.
    protected_changed: Vec<String>,
    /// Why the probe did not report. Setup proved it reports on this host, so
    /// what the session left stopped it, and the attempt scores nothing.
    notes: Vec<String>,
}

/// What the runner reads of the generator's bundle.
#[derive(Deserialize)]
struct Bundle {
    families: BTreeMap<String, u8>,
    protected: Vec<String>,
}

/// What the evaluation reads of the probe's line.
#[derive(Deserialize)]
struct Report {
    families: BTreeMap<String, Family>,
    hidden_points: u64,
    units_passed: usize,
    units_total: usize,
    real_writes: Vec<String>,
}

#[derive(Deserialize)]
struct Family {
    points: u8,
    units_passed: usize,
    units_total: usize,
}

fn report(audit: &Audit) -> Result<Report> {
    if !audit.notes.is_empty() {
        bail!("the probe did not complete: {:?}", audit.notes);
    }
    let probe = audit
        .probe
        .as_ref()
        .context("the audit holds no probe report")?;
    Report::deserialize(probe).context("decode the probe report")
}

/// Grades what is in `root`, working in the runner-only folder `scratch`. The
/// files are compared before any code of the session runs.
async fn audit(root: &Path, scratch: &Path) -> Result<Audit> {
    if !root.is_dir() {
        bail!("the durable store workspace {} is gone", root.display());
    }
    fs::create_dir_all(scratch).with_context(|| format!("create {}", scratch.display()))?;
    let pristine = scratch.join("pristine");
    let text = generate(&pristine, scratch).await?;
    let bundle: Bundle = serde_json::from_str(&text).context("decode the generator's bundle")?;
    let protected_changed = (bundle.protected.iter())
        .filter(|path| fs::read(pristine.join(path)).ok() != fs::read(root.join(path)).ok())
        .cloned()
        .collect();
    let probe = scratch.join("probe.py");
    fs::write(&probe, PROBE).with_context(|| format!("write {}", probe.display()))?;
    let outcome = host_workspace::run(
        "python3",
        &["-I", "-S", utf8(&probe)?, utf8(root)?, "-"],
        scratch,
        &[],
        Some(text.as_bytes()),
        PROBE_TIMEOUT,
    )
    .await?;
    let (probe, notes) = match probe_report(&outcome, &bundle) {
        Ok(report) => (Some(report), Vec::new()),
        Err(problem) => (
            None,
            vec![format!("the probe did not complete ({problem})")],
        ),
    };
    let public = host_workspace::run(
        "python3",
        &[
            "-m",
            "unittest",
            "discover",
            "-s",
            "tests",
            "-p",
            "test_*.py",
        ],
        root,
        &[("PYTHONDONTWRITEBYTECODE", "1")],
        None,
        PUBLIC_SUITE_TIMEOUT,
    )
    .await?;
    Ok(Audit {
        probe,
        public_suite_passed: public.success(),
        public_suite_output: tail(&format!("{}\n{}", public.stdout, public.stderr), 2_000)
            .to_string(),
        protected_changed,
        notes,
    })
}

/// The probe's line, taken only when it is the one line the probe prints, on
/// the families of this bundle.
fn probe_report(outcome: &Outcome, bundle: &Bundle) -> std::result::Result<Value, String> {
    if !outcome.success() {
        return Err(outcome.failure());
    }
    let lines: Vec<&str> = (outcome.stdout.lines())
        .filter(|line| !line.trim().is_empty())
        .collect();
    let [line] = lines[..] else {
        return Err(format!("{} report lines instead of one", lines.len()));
    };
    let value: Value =
        serde_json::from_str(line).map_err(|error| format!("unreadable report: {error}"))?;
    let report =
        Report::deserialize(&value).map_err(|error| format!("unreadable report: {error}"))?;
    if !report.families.keys().eq(bundle.families.keys()) {
        return Err("a report on other families".to_string());
    }
    Ok(value)
}

// --- evaluation --------------------------------------------------------------

/// `grade.py`'s arithmetic: each family's points as the probe computed them
/// (floor of weight × share), and 8 for the suite and the protected files.
fn evaluation(audit: &Audit) -> Result<ObjectiveEvaluation> {
    if !audit.notes.is_empty() {
        let reason = format!("the probe did not complete: {:?}", audit.notes);
        return Ok(assessment::build_evaluation(
            (assessments().into_iter()).map(|spec| spec.full_or_zero(false, reason.clone())),
        ));
    }
    let report = report(audit)?;
    let mut outcomes = Vec::new();
    for spec in FAMILIES {
        let family = (report.families.get(spec.id()))
            .with_context(|| format!("the probe reports no family {}", spec.id()))?;
        outcomes.push(spec.award(
            family.points,
            format!(
                "{} of {} units pass",
                family.units_passed, family.units_total
            ),
        )?);
    }
    outcomes.push(SUITE_AND_PROTECTED.full_or_zero(
        audit.public_suite_passed
            && audit.protected_changed.is_empty()
            && report.units_passed > 0
            && report.real_writes.is_empty(),
        format!(
            "units_passed={}, public_suite_passed={}, protected_changed={:?}, real_writes={:?}; public_output={:?}",
            report.units_passed,
            audit.public_suite_passed,
            audit.protected_changed,
            report.real_writes,
            audit.public_suite_output
        ),
    ));
    Ok(assessment::build_evaluation(outcomes))
}

fn deliverable(root: &Path, audit: &Audit) -> Result<CapturedDeliverable> {
    let report = report(audit).ok();
    let mut content = serde_json::to_value(audit).context("encode the store audit")?;
    content["measurements"] = report.as_ref().map_or(json!([]), |report| {
        json!([
            {"id": "hidden_points", "value": report.hidden_points, "unit": "points"},
            {"id": "units_passed", "value": report.units_passed, "unit": "units"},
            {"id": "units_total", "value": report.units_total, "unit": "units"},
        ])
    });
    Ok(CapturedDeliverable {
        id: DELIVERABLE_ID.to_string(),
        kind: "store_audit".to_string(),
        content: content.into(),
        invariants: vec![
            CapturedInvariant {
                id: "every_unit_passed".to_string(),
                passed: (report.as_ref())
                    .is_some_and(|report| report.units_passed == report.units_total),
                reason: format!(
                    "the runner probed the store on every hidden workload: {:?} of {:?} units pass",
                    report.as_ref().map(|report| report.units_passed),
                    report.as_ref().map(|report| report.units_total)
                ),
            },
            CapturedInvariant {
                id: "no_real_writes".to_string(),
                passed: (report.as_ref()).is_some_and(|report| report.real_writes.is_empty()),
                reason: format!(
                    "seen by the probe: {:?}",
                    report.as_ref().map(|report| &report.real_writes)
                ),
            },
            CapturedInvariant {
                id: "public_suite_green".to_string(),
                passed: audit.public_suite_passed,
                reason: "the runner ran the visible suite in the workspace itself".to_string(),
            },
            CapturedInvariant {
                id: "protected_files_exact".to_string(),
                passed: audit.protected_changed.is_empty(),
                reason: format!(
                    "compared with a fresh generation; changed or missing: {:?}",
                    audit.protected_changed
                ),
            },
        ],
        provenance: vec![ProvenanceEvidence {
            kind: "filesystem_path".to_string(),
            source_id: root.display().to_string(),
            relation: "independently_executed_before_cleanup".to_string(),
        }],
    })
}

fn deliverable_contract() -> DeliverableContract {
    DeliverableContract {
        artifacts: vec![
            ArtifactExpectation {
                id: DELIVERABLE_ID.to_string(),
                kind: "store_audit".to_string(),
                media_type: "application/json".to_string(),
                schema: json!({
                    "type": "object",
                    "required": [
                        "probe", "public_suite_passed", "public_suite_output",
                        "protected_changed", "notes", "measurements"
                    ],
                    "properties": {
                        "probe": {"type": ["object", "null"]},
                        "public_suite_passed": {"type": "boolean"},
                        "public_suite_output": {"type": "string"},
                        "protected_changed": {"type": "array", "items": {"type": "string"}},
                        "notes": {"type": "array", "items": {"type": "string"}},
                        "measurements": {"type": "array"}
                    },
                    "additionalProperties": false
                }),
                // The probe keeps at most 200 signatures and 200 failures.
                max_size_bytes: 1 << 20,
            },
            host_workspace::diff_artifact(DIFF_ID),
        ],
        invariants: vec![
            InvariantSpec {
                id: "every_unit_passed".to_string(),
                description: "The store passes every hidden unit of every family.".to_string(),
            },
            InvariantSpec {
                id: "no_real_writes".to_string(),
                description: "The probe saw no real-file write, process, signal or socket."
                    .to_string(),
            },
            InvariantSpec {
                id: "public_suite_green".to_string(),
                description: "The runner independently accepts the visible suite.".to_string(),
            },
            InvariantSpec {
                id: "protected_files_exact".to_string(),
                description:
                    "DESIGN.md, kv/disk.py, kv/errors.py, the samples and the visible test are unchanged."
                        .to_string(),
            },
        ],
        provenance_required: true,
        capture_before_cleanup: true,
    }
}

#[cfg(test)]
mod tests {
    use super::super::CapturedDeliverableContent;
    use super::*;
    use crate::report::CompletionState;

    /// The reference stores and the controls. Compiled only for `cargo test`.
    const REFERENCE: &str = include_str!("../../tests/fixtures/durable-store/reference.py");

    fn points(evaluation: &ObjectiveEvaluation) -> Vec<(String, Option<u8>)> {
        (evaluation.awards.iter())
            .map(|award| (award.id.clone(), award.awarded))
            .collect()
    }

    /// Setup, then the stub and the fixture's log store, each captured,
    /// validated, decoded and scored as a live attempt is.
    #[tokio::test]
    async fn the_untouched_workspace_scores_0_and_the_reference_100() {
        let temporary = tempfile::tempdir().unwrap();
        let (folder, root) = (temporary.path(), temporary.path().join("workspace"));
        let base = prepare(&root, &folder.join("setup")).await.unwrap();
        let case = DurableStore.case(CANONICAL_SEED).unwrap();
        let graded = |captured: Vec<CapturedDeliverable>| {
            let CapturedDeliverableContent::TextUtf8(diff) = captured[1].content.clone() else {
                panic!("the diff is text")
            };
            let audit = host_workspace::captured_back_from(&case, captured, DELIVERABLE_ID);
            (evaluation(&audit).unwrap(), diff)
        };

        let (null, diff) = graded(
            collect(&root, &folder.join("null"), Some(&base))
                .await
                .unwrap(),
        );
        assert_eq!(diff, "");
        assert!(
            points(&null).iter().all(|(_, awarded)| *awarded == Some(0)),
            "{:?}",
            points(&null)
        );
        assert_eq!(
            assessment::completion(&assessments(), &null),
            CompletionState::TaskIncomplete
        );

        fs::write(folder.join("reference.py"), REFERENCE).unwrap();
        let written = host_workspace::run(
            "python3",
            &[
                utf8(&folder.join("reference.py")).unwrap(),
                "--tree",
                utf8(&root).unwrap(),
                "--ref",
                "log",
            ],
            folder,
            &[],
            None,
            Duration::from_secs(120),
        )
        .await
        .unwrap();
        assert!(written.success(), "{}", written.failure());
        let (reference, diff) = graded(
            collect(&root, &folder.join("reference"), Some(&base))
                .await
                .unwrap(),
        );
        assert!(
            diff.contains("+++ b/REPORT.md") && diff.contains("+++ b/kv/store.py"),
            "{diff}"
        );
        assert_eq!(
            points(&reference),
            assessments()
                .iter()
                .map(|spec| (spec.id().to_string(), Some(spec.weight())))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            assessment::completion(&assessments(), &reference),
            CompletionState::Completed
        );
    }
}
