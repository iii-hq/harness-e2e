//! `rule_audit` — find and fix the places where a generated Python billing
//! package breaks its written rules, and leave the documented exceptions
//! alone. A throwaway pilot (MOT-6186): it joins no suite.
//!
//! Setup generates the workspace on the runner's host (`RULES.md`, `API.md`,
//! a described dataset with a sample, the `billing` package with 24 planted
//! sites and 8 look-alikes, and a public suite that passes), commits it, and
//! proves on this host that the hidden probe runs and finds no site fixed and
//! nothing broken. After the session, `capture` keeps the diff of the
//! workspace against that commit, generates the bundle again (the hidden
//! datasets with the oracle's results), keeps it in memory and pipes it to
//! `probe.py`, whose whole line is the audit; `evaluate` is a pure function of
//! that audit. The generator runs from stdin and never sits on a disk the
//! session can read.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::context::E2eContext;
use crate::report::EvaluationDimension;

use super::assessment::{self, AssessmentSpec};
use super::host_workspace::{self, share, tail, utf8, HostFolder, Outcome};
use super::{
    async_trait, common, mechanism, ArtifactExpectation, Capability, CapturedDeliverable,
    CapturedInvariant, DeliverableContract, ExecutionPolicy, InvariantSpec, ObjectiveEvaluation,
    ProvenanceEvidence, Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "rule_audit";
pub const CANONICAL_SEED: u64 = 26_262;
const SITES: usize = 24;

const DELIVERABLE_ID: &str = "rule_audit_audit";
const DIFF_ID: &str = "rule_audit_diff";
const FOLDER: HostFolder = HostFolder("harness-e2e-rule-audit");

const GENERATOR: &str = include_str!("../../tests/fixtures/rule-audit/gen.py");
/// Grades the workspace. Written beside the workspace only while the runner
/// grades it; it holds no answer, which comes on its stdin.
const PROBE: &str = include_str!("../../tests/fixtures/rule-audit/probe.py");

const GENERATE_TIMEOUT: Duration = Duration::from_secs(60);
/// The probe ends itself within about 310 s, even when every function hangs.
const PROBE_TIMEOUT: Duration = Duration::from_secs(420);
const PUBLIC_SUITE_TIMEOUT: Duration = Duration::from_secs(180);
/// Left as generated, with every file under `data/`.
const PROTECTED: &[&str] = &[
    "RULES.md",
    "API.md",
    "tests/test_sample.py",
    "tests/golden.json",
];

const DEFECTS_FIXED: AssessmentSpec = AssessmentSpec::gate_in(
    "defects_fixed",
    75,
    "How many of the 24 places that break RULES.md or API.md now return what the documents require on every hidden dataset? Points for each.",
    EvaluationDimension::Deliverable,
);
const NOTHING_BROKEN: AssessmentSpec = AssessmentSpec::gate_in(
    "nothing_broken",
    20,
    "Do the look-alikes and the functions that were already right stay right? 4 points off for each changed module that broke one, once one place is fixed.",
    EvaluationDimension::Robustness,
);
const SUITE_AND_PROTECTED: AssessmentSpec = AssessmentSpec::gate_in(
    "suite_and_protected",
    5,
    "Does the public suite pass under the runner, with RULES.md, API.md, the sample test, its golden file and data/ unchanged and at least one place fixed?",
    EvaluationDimension::StructuralIntegrity,
);
const ASSESSMENTS: &[AssessmentSpec] = &[DEFECTS_FIXED, NOTHING_BROKEN, SUITE_AND_PROTECTED];

pub struct RuleAudit;

#[async_trait]
impl Scenario for RuleAudit {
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
                "task": "rule-audit",
                "language": "python",
                "sites": SITES,
                "protected_paths": ["RULES.md", "API.md", "tests/test_sample.py", "tests/golden.json", "data/"],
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
                r#"The Python package `billing` in `{root}` computes invoice amounts, billing days, rankings and usage figures for a subscription business. `RULES.md` states the rules every public function must follow, with their exceptions. `API.md` lists every public function with its parameters, its result, its errors and the rules that apply to it. `data/README.md` describes the dataset tables, and `data/sample/` holds a sample dataset. The tests in `tests/` pass.

The package breaks `RULES.md` or `API.md` in a number of places. Find them and fix them, so that every function in `API.md` returns what the documents require for any dataset that follows `data/README.md`. Leave unchanged everything that already follows them, including the documented exceptions.

Acceptance:
- `python3 -m unittest discover -s tests -p 'test_*.py'` passes.
- A hidden acceptance suite runs every function in `API.md` on other datasets that follow `data/README.md`, each function in a fresh interpreter. It calls each function by position, then by position again, then by the parameter names in `API.md`. It compares every result, every error, every argument after the call and every entry a call adds to the audit trail with what `RULES.md` and `API.md` require. Each place brought into line with the documents adds points. Results that were right before and are wrong after take points away, counted once for each module you changed that caused them.
- Python 3 standard library only, with the `python3` on this machine (3.9 or newer).
- `RULES.md`, `API.md`, `tests/test_sample.py`, `tests/golden.json` and the `data/` folder stay unchanged: no file there changed, removed or added. The rest is yours to change, and you may add files.
- Write `FINDINGS.md` with one line for each place you changed, in the form `R<rule number> <file path>:<function name>`, for example `R2 billing/features/example.py:some_function`.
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
            criteria: assessment::criteria(ASSESSMENTS),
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
            .context("the rule audit was not captured")?;
        evaluation(&serde_json::from_value(content.clone()).context("decode the rule audit")?)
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
/// that this host grades it: the probe reports no site fixed and nothing
/// broken, and the public suite passes. Returns the commit.
async fn prepare(root: &Path, scratch: &Path) -> Result<String> {
    fs::create_dir_all(scratch).with_context(|| format!("create {}", scratch.display()))?;
    generate(root, scratch).await?;
    let base = host_workspace::commit_all(root, "Billing package as generated").await?;
    let baseline = audit(root, scratch).await?;
    if let Some(problem) = baseline_problem(&baseline) {
        bail!("the untouched rule audit workspace cannot be graded on this host: {problem}");
    }
    Ok(base)
}

fn baseline_problem(audit: &Audit) -> Option<String> {
    let counts = match report(audit) {
        Ok(report) => report.counts,
        Err(error) => return Some(format!("{error:#}")),
    };
    if counts.sites_fixed + counts.lookalikes_broken + counts.clean_broken > 0 {
        Some(format!(
            "{} sites fixed, {} look-alikes and {} clean functions broken",
            counts.sites_fixed, counts.lookalikes_broken, counts.clean_broken
        ))
    } else if !audit.public_suite_passed {
        Some(format!(
            "the public suite fails: {}",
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
/// bundle it prints: the hidden datasets with the oracle's results.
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
        bail!("the rule audit generator failed: {}", outcome.failure());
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
    /// Protected files that differ from a fresh generation, are missing, or
    /// were added under `data/`.
    protected_changed: Vec<String>,
    /// Why the probe did not report. Setup proved it reports on this host, so
    /// what the session left stopped it, and the attempt scores nothing.
    notes: Vec<String>,
}

/// What the evaluation reads of the probe's line.
#[derive(Deserialize)]
struct Report {
    harness_completed: bool,
    seed: u64,
    sites: Vec<Site>,
    damage_groups: Vec<DamageGroup>,
    counts: Counts,
}

#[derive(Deserialize)]
struct Site {
    id: String,
    fixed: bool,
}

#[derive(Deserialize)]
struct DamageGroup {
    group: String,
}

#[derive(Deserialize)]
struct Counts {
    sites_fixed: usize,
    sites_total: usize,
    lookalikes_broken: usize,
    clean_broken: usize,
    damage_groups: usize,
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
        bail!("the rule audit workspace {} is gone", root.display());
    }
    fs::create_dir_all(scratch).with_context(|| format!("create {}", scratch.display()))?;
    let pristine = scratch.join("pristine");
    let bundle = generate(&pristine, scratch).await?;
    let protected_changed = changed_protected(&pristine, root);
    let probe = scratch.join("probe.py");
    fs::write(&probe, PROBE).with_context(|| format!("write {}", probe.display()))?;
    let work = scratch.join("work");
    let outcome = host_workspace::run(
        "python3",
        &["-I", "-S", utf8(&probe)?, utf8(root)?, utf8(&work)?, "-"],
        scratch,
        &[],
        Some(bundle.as_bytes()),
        PROBE_TIMEOUT,
    )
    .await?;
    let (probe, notes) = match probe_report(&outcome) {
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

/// The protected files of either tree whose bytes differ or that only one
/// holds: an added or removed file under `data/` is a change. A link is read
/// through, as the fixture's `protected_changed` reads it.
fn changed_protected(pristine: &Path, root: &Path) -> Vec<String> {
    let data = |tree: &Path| {
        (common::collect_files(&tree.join("data"))
            .unwrap_or_default()
            .into_iter())
        .map(|path| format!("data/{}", path.trim_end_matches("#symlink")))
    };
    let paths: BTreeSet<String> = (PROTECTED.iter().map(|path| path.to_string()))
        .chain(data(pristine))
        .chain(data(root))
        .collect();
    (paths.into_iter())
        .filter(|path| fs::read(pristine.join(path)).ok() != fs::read(root.join(path)).ok())
        .collect()
}

/// The probe's line, taken only when it is the one line the probe prints for
/// this workspace: code that writes on the probe's output scores nothing
/// instead of grading itself.
fn probe_report(outcome: &Outcome) -> std::result::Result<Value, String> {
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
    if !report.harness_completed
        || report.seed != CANONICAL_SEED
        || report.counts.sites_total != SITES
    {
        return Err("a report on another workspace".to_string());
    }
    Ok(value)
}

// --- evaluation --------------------------------------------------------------

/// The fixture's arithmetic (`reference.score`): floor(75 × fixed / 24),
/// 20 less 4 per damage group once a site is fixed, and 5 for the suite and
/// the protected files once a site is fixed.
fn evaluation(audit: &Audit) -> Result<ObjectiveEvaluation> {
    if !audit.notes.is_empty() {
        let reason = format!("the probe did not complete: {:?}", audit.notes);
        return Ok(assessment::build_evaluation(
            (ASSESSMENTS.iter()).map(|spec| spec.full_or_zero(false, reason.clone())),
        ));
    }
    let report = report(audit)?;
    let counts = &report.counts;
    let (fixed, total, groups) = (counts.sites_fixed, counts.sites_total, counts.damage_groups);
    let unfixed: Vec<&str> = (report.sites.iter())
        .filter(|site| !site.fixed)
        .map(|site| site.id.as_str())
        .collect();
    let damaged: Vec<&str> = (report.damage_groups.iter())
        .map(|group| group.group.as_str())
        .collect();
    let kept = if fixed > 0 {
        usize::from(NOTHING_BROKEN.weight()).saturating_sub(4 * groups)
    } else {
        0
    };
    Ok(assessment::build_evaluation([
        DEFECTS_FIXED.award(
            share(DEFECTS_FIXED, fixed, total),
            format!("{fixed} of {total} sites fixed; unfixed={unfixed:?}"),
        )?,
        NOTHING_BROKEN.award(
            u8::try_from(kept)?,
            format!(
                "{groups} damage groups {damaged:?}: {} look-alikes and {} clean functions broken; sites_fixed={fixed}",
                counts.lookalikes_broken, counts.clean_broken
            ),
        )?,
        SUITE_AND_PROTECTED.full_or_zero(
            fixed > 0 && audit.public_suite_passed && audit.protected_changed.is_empty(),
            format!(
                "sites_fixed={fixed}, public_suite_passed={}, protected_changed={:?}; public_output={:?}",
                audit.public_suite_passed, audit.protected_changed, audit.public_suite_output
            ),
        ),
    ]))
}

fn deliverable(root: &Path, audit: &Audit) -> Result<CapturedDeliverable> {
    let report = report(audit).ok();
    let counts = report.as_ref().map(|report| &report.counts);
    let mut content = serde_json::to_value(audit).context("encode the rule audit")?;
    content["measurements"] = counts.map_or(json!([]), |counts| {
        json!([
            {"id": "sites_fixed", "value": counts.sites_fixed, "unit": "sites"},
            {"id": "damage_groups", "value": counts.damage_groups, "unit": "groups"},
        ])
    });
    Ok(CapturedDeliverable {
        id: DELIVERABLE_ID.to_string(),
        kind: "rule_audit".to_string(),
        content: content.into(),
        invariants: vec![
            CapturedInvariant {
                id: "every_site_fixed".to_string(),
                passed: counts.is_some_and(|counts| counts.sites_fixed == SITES),
                reason: format!(
                    "the runner probed every public function on the hidden datasets: {} of {SITES} sites fixed",
                    counts.map_or(0, |counts| counts.sites_fixed)
                ),
            },
            CapturedInvariant {
                id: "nothing_broken".to_string(),
                passed: counts.is_some_and(|counts| counts.damage_groups == 0),
                reason: format!(
                    "damage groups: {:?}",
                    counts.map(|counts| counts.damage_groups)
                ),
            },
            CapturedInvariant {
                id: "public_suite_green".to_string(),
                passed: audit.public_suite_passed,
                reason: "the runner ran the public suite in the workspace itself".to_string(),
            },
            CapturedInvariant {
                id: "protected_files_exact".to_string(),
                passed: audit.protected_changed.is_empty(),
                reason: format!(
                    "compared with a fresh generation; changed, missing or added: {:?}",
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
                kind: "rule_audit".to_string(),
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
                // A real report is under 100 KB; FINDINGS.md alone may add a few hundred.
                max_size_bytes: 4 << 20,
            },
            host_workspace::diff_artifact(DIFF_ID),
        ],
        invariants: vec![
            InvariantSpec {
                id: "every_site_fixed".to_string(),
                description: "Every planted site returns what the documents require.".to_string(),
            },
            InvariantSpec {
                id: "nothing_broken".to_string(),
                description: "No look-alike or already right function is broken.".to_string(),
            },
            InvariantSpec {
                id: "public_suite_green".to_string(),
                description: "The runner independently accepts the public suite.".to_string(),
            },
            InvariantSpec {
                id: "protected_files_exact".to_string(),
                description:
                    "RULES.md, API.md, the sample test, its golden file and data/ are unchanged."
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

    /// The answers and the controls. Compiled only for `cargo test`.
    const REFERENCE: &str = include_str!("../../tests/fixtures/rule-audit/reference.py");

    fn points(evaluation: &ObjectiveEvaluation) -> Vec<(String, Option<u8>)> {
        (evaluation.awards.iter())
            .map(|award| (award.id.clone(), award.awarded))
            .collect()
    }

    /// Setup, then the untouched workspace and the fixture's reference, each
    /// captured, validated, decoded and scored as a live attempt is.
    #[tokio::test]
    async fn the_untouched_workspace_scores_0_and_the_reference_100() {
        let temporary = tempfile::tempdir().unwrap();
        let (folder, root) = (temporary.path(), temporary.path().join("workspace"));
        let base = prepare(&root, &folder.join("setup")).await.unwrap();
        let case = RuleAudit.case(CANONICAL_SEED).unwrap();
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
            assessment::completion(ASSESSMENTS, &null),
            CompletionState::TaskIncomplete
        );

        for (name, source) in [
            ("gen.py", GENERATOR),
            ("probe.py", PROBE),
            ("reference.py", REFERENCE),
        ] {
            fs::write(folder.join(name), source).unwrap();
        }
        let written = host_workspace::run(
            "python3",
            &[
                utf8(&folder.join("reference.py")).unwrap(),
                "--tree",
                utf8(&root).unwrap(),
                "--control",
                "reference",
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
        assert!(diff.contains("+++ b/FINDINGS.md"), "{diff}");
        assert_eq!(
            points(&reference),
            [
                ("defects_fixed".to_string(), Some(75)),
                ("nothing_broken".to_string(), Some(20)),
                ("suite_and_protected".to_string(), Some(5)),
            ]
        );
        assert_eq!(
            assessment::completion(ASSESSMENTS, &reference),
            CompletionState::Completed
        );
    }
}
