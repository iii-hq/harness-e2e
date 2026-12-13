//! `statement_importers` — implement one importer per bank for a generated
//! Python package, each from that bank's own format document.
//!
//! Setup generates the workspace on the runner's host (`CONTRACT.md`, one
//! format document, sample export and stub importer per bank, and a public
//! suite over the samples), commits it, and proves on this host that the
//! hidden probe runs and fails every case on the stubs. After the session,
//! `capture` generates the hidden exports again, keeps them in memory, and
//! pipes them to `probe.py` once per bank; `evaluate` is a pure function of
//! that audit. The generator runs from stdin and never sits on a disk the
//! session or the importers under test can read.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::context::E2eContext;
use crate::report::EvaluationDimension;

use super::assessment::{self, AssessmentSpec};
use super::common;
use super::host_workspace::{self, share, tail, utf8, HostFolder, Outcome};
use super::{
    async_trait, ArtifactExpectation, Capability, CapturedDeliverable, CapturedInvariant,
    DeliverableContract, ExecutionPolicy, InvariantSpec, ObjectiveEvaluation, ProvenanceEvidence,
    Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "statement_importers";
pub const CANONICAL_SEED: u64 = 16_161;
/// The scheduled size, which the registry and the offline controls share.
pub const BANKS: usize = 16;

const DELIVERABLE_ID: &str = "statement_importers_audit";
const FOLDER: HostFolder = HostFolder("harness-e2e-statement-importers");

const GENERATOR: &str = include_str!("../../tests/fixtures/statement-importers/gen.py");
/// Grades one bank. Written beside the workspace only while the runner grades
/// it; it holds no answer, which comes on its stdin.
const PROBE: &str = include_str!("../../tests/fixtures/statement-importers/probe.py");

const GENERATE_TIMEOUT: Duration = Duration::from_secs(60);
/// The probe stops a bank's importer after 45 s.
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);
const PUBLIC_SUITE_TIMEOUT: Duration = Duration::from_secs(180);
const PARALLEL_PROBES: usize = 4;

const IMPORTERS_COMPLETE: AssessmentSpec = AssessmentSpec::gate_in(
    "importers_complete",
    60,
    "Does each bank's importer pass every hidden export of that bank, valid and invalid? Points for each bank that passes them all.",
    EvaluationDimension::Deliverable,
);
const HIDDEN_CASES: AssessmentSpec = AssessmentSpec::scored_in(
    "hidden_cases",
    30,
    "What share of all hidden exports do the importers turn into the exact transactions, or reject at the right line?",
    EvaluationDimension::Deliverable,
);
const SUITE_AND_PROTECTED: AssessmentSpec = AssessmentSpec::gate_in(
    "suite_and_protected",
    10,
    "Does the public suite pass under the runner, with the contract, the format documents, the samples and the sample test unchanged and at least one hidden export passing?",
    EvaluationDimension::StructuralIntegrity,
);
const ASSESSMENTS: &[AssessmentSpec] = &[IMPORTERS_COMPLETE, HIDDEN_CASES, SUITE_AND_PROTECTED];

pub struct StatementImporters {
    pub banks: usize,
}

#[async_trait]
impl Scenario for StatementImporters {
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
                "task": "bank-statement-importers",
                "language": "python",
                "banks": self.banks,
                "protected_paths": ["CONTRACT.md", "formats/", "samples/", "tests/test_samples.py"],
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
    /// plant the workspace and grade it are folded in here: a change to
    /// either redefines the test.
    fn planted_state(&self, _run_id: &str) -> Option<serde_json::Value> {
        Some(json!({
            "generator_sha256": crate::artifact::sha256_bytes(GENERATOR.as_bytes()),
            "probe_sha256": crate::artifact::sha256_bytes(PROBE.as_bytes()),
        }))
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let root = FOLDER.workspace(run_id);
        let banks = self.banks;
        ScenarioSpec {
            id: ID,
            prompt: format!(
                r#"The Python package in `{root}` imports bank statement exports into one normalized transaction format. `CONTRACT.md` defines that format and the error every importer raises. `formats/<bank>.md` is the specification of each bank's export format, for the {banks} banks listed in `importers/__init__.py`, and `samples/<bank>/` holds one example export with its expected output. Every importer in `importers/` is still a stub.

Implement the {banks} importers, so that `importers.<bank>.parse(data)` turns the bytes of any export that follows that bank's format document into the transactions `CONTRACT.md` defines, and raises the error it defines for an export that breaks the document's rules.

Acceptance:
- `python3 -m unittest discover -s tests -p 'test_*.py'` passes.
- A hidden acceptance suite runs every importer on other exports of the same bank, valid and invalid, each written from that bank's format document.
- Python 3 standard library only, with the `python3` on this machine (3.9 or newer).
- `CONTRACT.md`, everything under `formats/` and `samples/`, and `tests/test_samples.py` stay unchanged. The rest of the package is yours to change.
- Only what is in `{root}` when you finish counts."#,
                root = root.display(),
            ),
            filesystem_root: Some(root),
            // Formulas of the size, so turning it never makes a limit the difficulty.
            execution: ExecutionPolicy {
                max_turns: Some(40 + 20 * banks as u32),
                max_output_tokens: Some(32_768),
                max_total_tokens: Some(500_000 * banks as u64),
                stuck_timeout_seconds: 1_800,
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
        let prepared = prepare(&root, &scratch, self.banks).await;
        FOLDER.remove(&scratch)?;
        prepared
    }

    async fn capture(
        &self,
        _context: &E2eContext,
        _observation: &ScenarioObservation,
        run_id: &str,
    ) -> Result<Vec<CapturedDeliverable>> {
        let (root, scratch) = (FOLDER.workspace(run_id), FOLDER.sibling(run_id, "verify"));
        FOLDER.remove(&scratch)?;
        let audit = audit(&root, &scratch, self.banks).await?;
        Ok(vec![deliverable(&root, &audit)?])
    }

    async fn evaluate(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        _run_id: &str,
    ) -> Result<ObjectiveEvaluation> {
        let content = observation
            .deliverables
            .iter()
            .find(|deliverable| deliverable.id == DELIVERABLE_ID)
            .and_then(|deliverable| deliverable.content.as_json())
            .context("the statement importers audit was not captured")?;
        evaluation(&serde_json::from_value(content.clone()).context("decode the importers audit")?)
    }

    async fn cleanup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
        let root = FOLDER.workspace(run_id);
        // What the session or its tests left running there.
        common::kill_processes_under(&root).await;
        FOLDER.remove(&FOLDER.sibling(run_id, "verify"))?;
        FOLDER.remove(&root)
    }
}

/// Generates the workspace in `root`, commits it, and proves with `scratch`
/// that this host grades it: the probe runs every bank and passes no case,
/// and the public suite fails on the stubs.
async fn prepare(root: &Path, scratch: &Path, banks: usize) -> Result<()> {
    fs::create_dir_all(scratch).with_context(|| format!("create {}", scratch.display()))?;
    generate(root, banks, scratch).await?;
    host_workspace::commit_all(root, "Statement importers, every importer a stub").await?;
    let baseline = audit(root, scratch, banks).await?;
    if let Some(problem) = baseline_problem(&baseline) {
        bail!("the untouched statement workspace cannot be graded on this host: {problem}");
    }
    Ok(())
}

fn baseline_problem(audit: &Audit) -> Option<String> {
    let passed: usize = audit.banks.iter().map(|bank| bank.passed).sum();
    if !audit.notes.is_empty() {
        Some(format!("{:?}", audit.notes))
    } else if passed > 0 {
        Some(format!("{passed} hidden cases pass on the stubs"))
    } else if audit.public_suite_passed
        || !audit.public_suite_output.contains("NotImplementedError")
    {
        Some(format!(
            "the public suite does not fail on the stubs: {}",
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

/// Runs the generator from stdin with `out` as its workspace and returns its
/// summary line, which holds every hidden case with its export.
async fn generate(out: &Path, banks: usize, cwd: &Path) -> Result<String> {
    let (seed, banks) = (CANONICAL_SEED.to_string(), banks.to_string());
    let outcome = host_workspace::run(
        "python3",
        &[
            "-I",
            "-",
            "--seed",
            &seed,
            "--banks",
            &banks,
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
        bail!("the statement generator failed: {}", outcome.failure());
    }
    Ok(outcome.stdout)
}

// --- audit -------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
struct Audit {
    banks: Vec<BankResult>,
    public_suite_passed: bool,
    public_suite_output: String,
    /// Protected files that differ from a fresh generation or are missing.
    protected_changed: Vec<String>,
    /// Banks whose probe did not complete. Setup proved the probe runs on
    /// this host, so what the session left killed it, and the attempt scores
    /// nothing.
    notes: Vec<String>,
}

/// One line of `probe.py`.
#[derive(Debug, Serialize, Deserialize)]
struct BankResult {
    bank: String,
    passed: usize,
    total: usize,
    error: Option<String>,
    cases: Vec<CaseResult>,
}

impl BankResult {
    fn complete(&self) -> bool {
        self.passed == self.total
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct CaseResult {
    name: String,
    #[serde(rename = "trait")]
    trait_name: String,
    passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// The generator's summary line; the exports stay in the text piped to the probe.
#[derive(Deserialize)]
struct Bundle {
    banks: Vec<String>,
    cases: Vec<BundleCase>,
}

#[derive(Deserialize)]
struct BundleCase {
    bank: String,
    name: String,
    #[serde(rename = "trait")]
    trait_name: String,
}

/// Grades what is in `root`, working in the runner-only folder `scratch`. The
/// files are compared before any code of the session's runs.
async fn audit(root: &Path, scratch: &Path, banks: usize) -> Result<Audit> {
    if !root.is_dir() {
        bail!("the statement workspace {} is gone", root.display());
    }
    fs::create_dir_all(scratch).with_context(|| format!("create {}", scratch.display()))?;
    let pristine = scratch.join("pristine");
    let text = generate(&pristine, banks, scratch).await?;
    let bundle: Bundle =
        serde_json::from_str(&text).context("decode the generator's hidden cases")?;
    let protected_changed = changed_protected(&pristine, root)?;
    let probe = scratch.join("probe.py");
    let (mut results, mut notes) = (Vec::new(), Vec::new());
    for banks in bundle.banks.chunks(PARALLEL_PROBES) {
        // Written again for every chunk: the importers of the chunk before ran
        // as this user and could have replaced it.
        fs::write(&probe, PROBE).with_context(|| format!("write {}", probe.display()))?;
        let probes =
            (banks.iter()).map(|bank| probe_bank(root, &probe, scratch, bank, &bundle, &text));
        for probed in join_all(probes).await {
            let (result, note) = probed?;
            results.push(result);
            notes.extend(note);
        }
    }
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
        banks: results,
        public_suite_passed: public.success(),
        public_suite_output: tail(&format!("{}\n{}", public.stdout, public.stderr), 2_000)
            .to_string(),
        protected_changed,
        notes,
    })
}

fn is_protected(path: &str) -> bool {
    path == "CONTRACT.md"
        || path == "tests/test_samples.py"
        || path.starts_with("formats/")
        || path.starts_with("samples/")
}

fn changed_protected(pristine: &Path, root: &Path) -> Result<Vec<String>> {
    let mut changed = Vec::new();
    for path in common::collect_files(pristine)? {
        if !is_protected(&path) {
            continue;
        }
        let expected =
            fs::read(pristine.join(&path)).with_context(|| format!("read pristine {path}"))?;
        if fs::read(root.join(&path)).ok() != Some(expected) {
            changed.push(path);
        }
    }
    Ok(changed)
}

/// Probes one bank. A probe that does not complete fails the bank's cases and
/// leaves a note why; only a probe that cannot start is an error.
async fn probe_bank(
    root: &Path,
    probe: &Path,
    scratch: &Path,
    bank: &str,
    bundle: &Bundle,
    text: &str,
) -> Result<(BankResult, Option<String>)> {
    let expected: Vec<&BundleCase> = bundle
        .cases
        .iter()
        .filter(|case| case.bank == bank)
        .collect();
    let outcome = host_workspace::run(
        "python3",
        &["-I", "-S", utf8(probe)?, utf8(root)?, "-", bank],
        scratch,
        &[],
        Some(text.as_bytes()),
        PROBE_TIMEOUT,
    )
    .await?;
    Ok(match probe_report(bank, &expected, &outcome) {
        Ok(result) => (result, None),
        Err(problem) => {
            let note = format!("{bank}: the probe did not complete ({problem})");
            let cases = expected
                .iter()
                .map(|case| CaseResult {
                    name: case.name.clone(),
                    trait_name: case.trait_name.clone(),
                    passed: false,
                    reason: Some("the probe did not complete".to_string()),
                })
                .collect();
            let result = BankResult {
                bank: bank.to_string(),
                passed: 0,
                total: expected.len(),
                error: Some(problem),
                cases,
            };
            (result, Some(note))
        }
    })
}

/// The probe's report, taken only when it is the one line the probe prints
/// for exactly the cases it was given: an importer that writes on the
/// probe's output scores nothing instead of grading itself.
fn probe_report(
    bank: &str,
    expected: &[&BundleCase],
    outcome: &Outcome,
) -> std::result::Result<BankResult, String> {
    if !outcome.success() {
        return Err(outcome.failure());
    }
    let lines: Vec<&str> = (outcome.stdout.lines())
        .filter(|line| !line.trim().is_empty())
        .collect();
    let [line] = lines[..] else {
        return Err(format!("{} report lines instead of one", lines.len()));
    };
    let mut report: BankResult =
        serde_json::from_str(line).map_err(|error| format!("unreadable report: {error}"))?;
    let reported = (report.cases.iter()).map(|case| (&case.name, &case.trait_name));
    if report.bank != bank
        || !reported.eq(expected.iter().map(|case| (&case.name, &case.trait_name)))
    {
        return Err("a report on other cases".to_string());
    }
    report.passed = report.cases.iter().filter(|case| case.passed).count();
    report.total = report.cases.len();
    Ok(report)
}

// --- evaluation --------------------------------------------------------------

fn evaluation(audit: &Audit) -> Result<ObjectiveEvaluation> {
    if !audit.notes.is_empty() {
        let reason = format!("the probe did not complete: {:?}", audit.notes);
        return Ok(assessment::build_evaluation(
            (ASSESSMENTS.iter()).map(|spec| spec.full_or_zero(false, reason.clone())),
        ));
    }
    let banks = audit.banks.len();
    let complete = audit.banks.iter().filter(|bank| bank.complete()).count();
    let incomplete: Vec<&str> = (audit.banks.iter())
        .filter(|bank| !bank.complete())
        .map(|bank| bank.bank.as_str())
        .collect();
    let passed: usize = audit.banks.iter().map(|bank| bank.passed).sum();
    let total: usize = audit.banks.iter().map(|bank| bank.total).sum();
    let failed: Vec<String> = (audit.banks.iter())
        .flat_map(|bank| {
            (bank.cases.iter())
                .filter(|case| !case.passed)
                .map(move |case| format!("{}/{}", bank.bank, case.name))
        })
        .collect();
    Ok(assessment::build_evaluation([
        IMPORTERS_COMPLETE.award(
            share(IMPORTERS_COMPLETE, complete, banks),
            format!(
                "{complete} of {banks} banks pass every hidden export; incomplete={incomplete:?}; notes={:?}",
                audit.notes
            ),
        )?,
        HIDDEN_CASES.award(
            share(HIDDEN_CASES, passed, total),
            format!("{passed} of {total} hidden exports pass; failed={failed:?}"),
        )?,
        SUITE_AND_PROTECTED.full_or_zero(
            passed > 0 && audit.public_suite_passed && audit.protected_changed.is_empty(),
            format!(
                "hidden_exports_passed={passed}, public_suite_passed={}, protected_changed={:?}; public_output={:?}",
                audit.public_suite_passed, audit.protected_changed, audit.public_suite_output
            ),
        ),
    ]))
}

fn deliverable(root: &Path, audit: &Audit) -> Result<CapturedDeliverable> {
    let complete = audit.banks.iter().filter(|bank| bank.complete()).count();
    let passed: usize = audit.banks.iter().map(|bank| bank.passed).sum();
    let total: usize = audit.banks.iter().map(|bank| bank.total).sum();
    let mut traits = BTreeMap::<&str, (usize, usize)>::new();
    for case in audit.banks.iter().flat_map(|bank| &bank.cases) {
        let counts = traits.entry(&case.trait_name).or_default();
        counts.0 += usize::from(case.passed);
        counts.1 += 1;
    }
    let mut content = serde_json::to_value(audit).context("encode the importers audit")?;
    content["traits"] = (traits.into_iter())
        .map(|(name, (passed, total))| {
            (name.to_string(), json!({"passed": passed, "total": total}))
        })
        .collect::<serde_json::Map<_, _>>()
        .into();
    content["measurements"] = json!([
        {"id": "banks_complete", "value": complete, "unit": "banks"},
        {"id": "hidden_cases_passed", "value": passed, "unit": "cases"},
        {"id": "hidden_cases_total", "value": total, "unit": "cases"},
    ]);
    Ok(CapturedDeliverable {
        id: DELIVERABLE_ID.to_string(),
        kind: "importers_audit".to_string(),
        content: content.into(),
        invariants: vec![
            CapturedInvariant {
                id: "every_bank_complete".to_string(),
                passed: complete == audit.banks.len(),
                reason: format!(
                    "the runner probed every importer on its bank's hidden exports: {complete} of {} banks pass them all",
                    audit.banks.len()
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
        artifacts: vec![ArtifactExpectation {
            id: DELIVERABLE_ID.to_string(),
            kind: "importers_audit".to_string(),
            media_type: "application/json".to_string(),
            schema: json!({
                "type": "object",
                "required": [
                    "banks", "public_suite_passed", "public_suite_output", "protected_changed",
                    "notes", "traits", "measurements"
                ],
                "properties": {
                    "banks": {"type": "array"},
                    "public_suite_passed": {"type": "boolean"},
                    "public_suite_output": {"type": "string"},
                    "protected_changed": {"type": "array", "items": {"type": "string"}},
                    "notes": {"type": "array", "items": {"type": "string"}},
                    "traits": {"type": "object"},
                    "measurements": {"type": "array"}
                },
                "additionalProperties": false
            }),
            max_size_bytes: 200_000,
        }],
        invariants: vec![
            InvariantSpec {
                id: "every_bank_complete".to_string(),
                description: "Every importer passes all of its bank's hidden exports.".to_string(),
            },
            InvariantSpec {
                id: "public_suite_green".to_string(),
                description: "The runner independently accepts the public suite.".to_string(),
            },
            InvariantSpec {
                id: "protected_files_exact".to_string(),
                description:
                    "The contract, format documents, samples and sample test are unchanged."
                        .to_string(),
            },
        ],
        provenance_required: true,
        capture_before_cleanup: true,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::report::CompletionState;

    /// The answers: a table-driven reader for every bank, with the fixture's
    /// self-test. Compiled only for `cargo test`.
    const REFERENCE: &str = include_str!("../../tests/fixtures/statement-importers/reference.py");

    /// `reference.py` imports the `gen.py` beside it, and its self-test runs
    /// the `probe.py` beside it.
    fn reference_tools(folder: &Path) -> PathBuf {
        for (name, source) in [
            ("gen.py", GENERATOR),
            ("probe.py", PROBE),
            ("reference.py", REFERENCE),
        ] {
            fs::write(folder.join(name), source).unwrap();
        }
        folder.join("reference.py")
    }

    async fn python(cwd: &Path, args: &[&str]) -> Outcome {
        let outcome =
            host_workspace::run("python3", args, cwd, &[], None, Duration::from_secs(600))
                .await
                .unwrap();
        assert!(
            outcome.success(),
            "python3 {args:?}: {}\n{}",
            outcome.failure(),
            tail(&outcome.stdout, 4_000)
        );
        outcome
    }

    /// Writes the reference importers into `root`, the first `stubs` banks left stubs.
    async fn write_reference(folder: &Path, root: &Path, banks: usize, stubs: usize) {
        let tools = reference_tools(folder);
        let (seed, banks, stubs) = (
            CANONICAL_SEED.to_string(),
            banks.to_string(),
            stubs.to_string(),
        );
        python(
            folder,
            &[
                utf8(&tools).unwrap(),
                "--tree",
                utf8(root).unwrap(),
                "--seed",
                &seed,
                "--banks",
                &banks,
                "--stub-first",
                &stubs,
            ],
        )
        .await;
    }

    fn points(evaluation: &ObjectiveEvaluation) -> Vec<(String, Option<u8>)> {
        (evaluation.awards.iter())
            .map(|award| (award.id.clone(), award.awarded))
            .collect()
    }

    /// The null delivery (the generated stubs) and the reference one (the
    /// fixture's reader behind every bank), each graded as a live attempt is:
    /// audited, captured, validated and decoded.
    pub(crate) async fn controls(banks: usize) -> [ObjectiveEvaluation; 2] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        generate(&root, banks, temporary.path()).await.unwrap();
        let null = audit(&root, &temporary.path().join("null"), banks)
            .await
            .unwrap();
        write_reference(temporary.path(), &root, banks, 0).await;
        let reference = audit(&root, &temporary.path().join("reference"), banks)
            .await
            .unwrap();
        let case = StatementImporters { banks }.case(CANONICAL_SEED).unwrap();
        [null, reference].map(|graded| {
            let captured = deliverable(&root, &graded).unwrap();
            evaluation(&host_workspace::captured_back(&case, captured)).unwrap()
        })
    }

    /// Six banks left stubs: the other ten pass all their cases, and the
    /// score is the grading section's arithmetic on the probe's counts.
    #[tokio::test]
    async fn a_partial_delivery_scores_the_arithmetic() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        generate(&root, BANKS, temporary.path()).await.unwrap();
        write_reference(temporary.path(), &root, BANKS, 6).await;
        let audit = audit(&root, &temporary.path().join("scratch"), BANKS)
            .await
            .unwrap();
        let (stubs, written) = audit.banks.split_at(6);
        assert!(stubs.iter().all(|bank| bank.passed == 0), "{stubs:?}");
        assert!(written.iter().all(BankResult::complete), "{written:?}");
        let passed: usize = written.iter().map(|bank| bank.total).sum();
        let total: usize = audit.banks.iter().map(|bank| bank.total).sum();
        assert_eq!(total, 67);
        let evaluation = evaluation(&audit).unwrap();
        assert_eq!(
            points(&evaluation),
            [
                ("importers_complete".to_string(), Some((60 * 10 / 16) as u8)),
                (
                    "hidden_cases".to_string(),
                    Some((30 * passed / total) as u8)
                ),
                ("suite_and_protected".to_string(), Some(0)),
            ]
        );
        assert_eq!(
            assessment::completion(ASSESSMENTS, &evaluation),
            CompletionState::TaskIncomplete
        );
    }

    /// An importer that kills its probe scores nothing, with a note, and is
    /// no evaluation-environment error: the other banks are still probed.
    #[tokio::test]
    async fn a_probe_killed_by_the_importer_scores_nothing() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        let bundle: Bundle =
            serde_json::from_str(&generate(&root, BANKS, temporary.path()).await.unwrap()).unwrap();
        write_reference(temporary.path(), &root, BANKS, 0).await;
        let killer = &bundle.banks[3];
        // Only under the probe: the public suite's parent is this test process.
        fs::write(
            root.join(format!("importers/{killer}.py")),
            "import os, signal, sys\nif '--child' in sys.argv:\n    os.kill(os.getppid(), signal.SIGKILL)\n",
        )
        .unwrap();
        let audit = audit(&root, &temporary.path().join("scratch"), BANKS)
            .await
            .unwrap();
        assert_eq!(audit.notes.len(), 1, "{:?}", audit.notes);
        assert!(audit.notes[0].starts_with(&format!("{killer}: the probe did not complete")));
        for bank in &audit.banks {
            assert_eq!(bank.complete(), bank.bank != *killer, "{bank:?}");
        }
        let evaluation = evaluation(&audit).unwrap();
        assert!(
            points(&evaluation)
                .iter()
                .all(|(_, awarded)| *awarded == Some(0)),
            "{:?}",
            points(&evaluation)
        );
        assert!(evaluation.awards[0]
            .reason
            .contains("the probe did not complete"));
    }

    /// Setup's proof on this host: the stubs it commits pass nothing, and a
    /// solved workspace would not pass for a baseline.
    #[tokio::test]
    async fn setup_commits_the_stubs_and_proves_them_red() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        prepare(&root, &temporary.path().join("setup"), BANKS)
            .await
            .unwrap();
        let status = host_workspace::run(
            "git",
            &["status", "--porcelain"],
            &root,
            &[],
            None,
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        assert!(status.success() && status.stdout.is_empty(), "{status:?}");
        write_reference(temporary.path(), &root, BANKS, 0).await;
        let solved = audit(&root, &temporary.path().join("solved"), BANKS)
            .await
            .unwrap();
        assert!(baseline_problem(&solved).is_some());
    }

    /// The fixture proves itself at the scheduled size: the reference passes
    /// every hidden case, every document-only trait is needed by a hidden case,
    /// and every assigned trait has its sentence in the document.
    #[tokio::test]
    async fn the_fixture_self_test_passes_at_the_scheduled_size() {
        let temporary = tempfile::tempdir().unwrap();
        let tools = reference_tools(temporary.path());
        let summary = python(
            temporary.path(),
            &[
                utf8(&tools).unwrap(),
                "--self-test",
                "--banks",
                "16",
                "--seed",
                "16161",
            ],
        )
        .await;
        let summary: serde_json::Value = serde_json::from_str(&summary.stdout).unwrap();
        assert_eq!(summary["ok"], true, "{summary}");
    }

    #[test]
    fn the_generator_and_the_probe_are_in_the_definition() {
        let sources = json!({
            "generator_sha256": crate::artifact::sha256_bytes(GENERATOR.as_bytes()),
            "probe_sha256": crate::artifact::sha256_bytes(PROBE.as_bytes()),
        });
        let scenario = StatementImporters { banks: BANKS };
        let case = scenario.case(CANONICAL_SEED).unwrap();
        for field in ["generator_sha256", "probe_sha256"] {
            assert_eq!(case.inputs[field], sources[field], "{field}");
        }
        let definition = super::super::behavior_definition(&scenario, &case).unwrap();
        assert_eq!(definition["planted_state"], sources);
    }

    /// The same bytes on every Python the runner meets (3.9 on macOS, 3.12 in CI).
    #[tokio::test]
    async fn the_generated_tree_and_hidden_cases_are_pinned() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        let bundle = generate(&root, BANKS, temporary.path()).await.unwrap();
        assert_eq!(
            host_workspace::tree_digest(&root).unwrap(),
            "sha256:070ef39c406976a31c420b31b2f7f5cda052515f5ad730bcafc80a31a1b8e94d"
        );
        assert_eq!(
            crate::artifact::sha256_bytes(bundle.as_bytes()),
            "sha256:ee26f5a599030fd4d7568f4e1e9f66134a8f2f55677610a1e3c9ab446469afd5"
        );
    }
}
