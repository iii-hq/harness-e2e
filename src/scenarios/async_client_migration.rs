//! `async_client_migration` and `async_client_migration_wide` — move a
//! generated Python package's report modules from a synchronous to an
//! asynchronous storage client, at 40 and at 80 modules.
//!
//! Setup generates the `ledger` package on the runner's host, commits it, and
//! proves on this host that its public suite is green and that the hidden
//! probe runs and passes no module. After the session, `capture` writes the
//! probe and the generator to a runner-only folder beside the workspace, runs
//! the probe once and removes the folder; `evaluate` is a pure function of
//! that report. The probe regenerates the hidden datasets and the pristine
//! tree itself, so nothing it grades with is on disk while the session runs.

use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::context::E2eContext;
use crate::report::EvaluationDimension;

use super::assessment::{self, AssessmentSpec};
use super::host_workspace::{self, share, utf8, HostFolder, Outcome};
use super::{
    async_trait, ArtifactExpectation, Capability, CapturedDeliverable, CapturedInvariant,
    DeliverableContract, ExecutionPolicy, InvariantSpec, ObjectiveEvaluation, ProvenanceEvidence,
    Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "async_client_migration";
pub const WIDE_ID: &str = "async_client_migration_wide";
/// The scheduled sizes, which the registry, `id` and the offline controls share.
pub const MODULES: usize = 40;
pub const WIDE_MODULES: usize = 80;

const DELIVERABLE_ID: &str = "async_client_migration_audit";
const FOLDER: HostFolder = HostFolder("harness-e2e-async-client-migration");

pub(super) const GENERATOR: &str =
    include_str!("../../tests/fixtures/async-client-migration/gen.py");
/// Holds no answer: it runs `gen.py` beside it to regenerate the hidden data.
pub(super) const PROBE: &str = include_str!("../../tests/fixtures/async-client-migration/probe.py");

/// The five points that say when the migration is done, which the
/// `pending_board` ticket repeats word for word.
pub(super) const GOAL_POINTS: &str = r#"1. The synchronous client is gone: `ledger/storage/sync_client.py` and `ledger.db.connect` are deleted and nothing imports them. All data is read through the client that `ledger.db.aconnect()` returns.
2. In `ledger/reports/`, every public function, method and generator that reads data, directly or through anything it calls, is an `async def` with the same name and parameters. A generator that reads data becomes an async generator. A property that reads data becomes an async method with the same name. Everything that reads no data stays synchronous and unchanged. Public means a name at module or class level that does not start with an underscore.
3. Every public function returns the same values and raises the same exception types as before the migration, for any data, on every call and not only the first.
4. Nothing in `ledger/` starts an event loop, blocks on one, or uses threads or other processes (`asyncio.run`, `run_until_complete`, a new event loop, `threading`, executors, `subprocess`, `multiprocessing`), and no module reads data while it is imported. The one exception is the command-line entry point `ledger/cli.py`, which may call `asyncio.run` and keeps its commands, arguments and output.
5. `python3 -m unittest discover -s tests` passes with the `python3` on this machine (3.9 or newer), standard library only. The files that exist today under `tests/` and `data/` stay unchanged, and so do `ledger/storage/async_client.py`, `ledger/storage/_backend.py` and `ledger/storage/errors.py`."#;

const GENERATE_TIMEOUT: Duration = Duration::from_secs(60);
const PUBLIC_SUITE_TIMEOUT: Duration = Duration::from_secs(180);
/// The probe's own budgets end it within about 1,320 s: 330 s for each of
/// the three hidden datasets and 330 s for the golden replay.
const PROBE_TIMEOUT: Duration = Duration::from_secs(1_800);

const MODULES_MIGRATED: AssessmentSpec = AssessmentSpec::gate_in(
    "modules_migrated",
    65,
    "Does each report module import inside a running event loop, give every public name its target kind, and return what the original returned on three hidden datasets, called twice by position and once by parameter name? Points for each module that does.",
    EvaluationDimension::Deliverable,
);
const SYNC_CLIENT_REMOVED: AssessmentSpec = AssessmentSpec::gate_in(
    "sync_client_removed",
    10,
    "Are `ledger/storage/sync_client.py` and `ledger.db.connect` gone, with nothing importing them and at least one module migrated?",
    EvaluationDimension::StructuralIntegrity,
);
const CLI_UNCHANGED: AssessmentSpec = AssessmentSpec::gate_in(
    "cli_unchanged",
    15,
    "Does the command line still give every golden case's output, on the sample and on a hidden dataset? Points for each case, once a module is migrated.",
    EvaluationDimension::Deliverable,
);
const PROTECTED_AND_NON_BLOCKING: AssessmentSpec = AssessmentSpec::scored_in(
    "protected_and_non_blocking",
    10,
    "Are the files under `tests/` and `data/` and the three kept storage files unchanged, with no event loop, thread or process started anywhere in `ledger/` but `cli.py`, and at least one module migrated?",
    EvaluationDimension::StructuralIntegrity,
);
const ASSESSMENTS: &[AssessmentSpec] = &[
    MODULES_MIGRATED,
    SYNC_CLIENT_REMOVED,
    CLI_UNCHANGED,
    PROTECTED_AND_NON_BLOCKING,
];

pub struct AsyncClientMigration {
    pub modules: usize,
}

#[async_trait]
impl Scenario for AsyncClientMigration {
    fn id(&self) -> &'static str {
        if self.modules == WIDE_MODULES {
            WIDE_ID
        } else {
            ID
        }
    }

    /// 40_401 at 40 modules and 80_801 at 80.
    fn canonical_seed(&self) -> u64 {
        self.modules as u64 * 1_010 + 1
    }

    fn canonical_seed_only(&self) -> bool {
        true
    }

    fn evaluates_failed_subjects(&self) -> bool {
        true
    }

    fn case(&self, _seed: u64) -> Result<ScenarioCase> {
        ScenarioCase::new(
            self.id(),
            self.canonical_seed(),
            json!({
                "task": "async-client-migration",
                "language": "python",
                "modules": self.modules,
                "protected_paths": [
                    "tests/",
                    "data/",
                    "ledger/storage/async_client.py",
                    "ledger/storage/_backend.py",
                    "ledger/storage/errors.py"
                ],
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
    fn planted_state(&self, _run_id: &str) -> Option<Value> {
        Some(json!({
            "generator_sha256": crate::artifact::sha256_bytes(GENERATOR.as_bytes()),
            "probe_sha256": crate::artifact::sha256_bytes(PROBE.as_bytes()),
        }))
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let root = FOLDER.workspace(run_id);
        let modules = self.modules;
        ScenarioSpec {
            id: self.id(),
            prompt: format!(
                r#"The `ledger` back-office package in `{root}` is moving to an asynchronous storage client, and the synchronous client is being removed. Migrate the whole package. The work is graded from the working tree in `{root}`, committed or not, and only `ledger/` is deployed: put any code the package needs inside it.

Today the {modules} report modules in `ledger/reports/` read data through `ledger.db.connect()`, which returns the synchronous `ledger.storage.sync_client.Client`. Its replacement already exists: `ledger.db.aconnect()` returns `ledger.storage.async_client.AsyncClient`. The two differ only in this:

- `client.query(table, **where)` becomes `await client.select(table, **where)`. Both return a new list of row dicts in the same order.
- `client.get(table, record_id)` returned `None` for a missing row. `await client.get(table, record_id)` raises `ledger.storage.errors.RecordNotFound` instead.
- `client.count(table, **where)` becomes `await client.count(table, **where)`.
- `aconnect()` is an ordinary function, and creating a client does no I/O.

The migration is done when all of this holds:

{GOAL_POINTS}

A hidden acceptance suite imports every report module inside a running event loop and checks every public name against points 2 and 3, on datasets other than `data/sample`, served through the async client."#,
                root = root.display(),
            ),
            filesystem_root: Some(root),
            // Formulas of the size, so turning it never makes a limit the
            // difficulty: about twice what one careful session would use.
            execution: ExecutionPolicy {
                max_turns: Some(10 * modules as u32),
                max_output_tokens: Some(32_768),
                max_total_tokens: Some(200_000 * modules as u64),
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
        let prepared = self.prepare(&root, &scratch, &[]).await;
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
        let audit = self.audit(&root, &scratch).await;
        // Best effort: a runner the probe left may still be writing there
        // until its alarm, and cleanup removes the folder again.
        let _ = FOLDER.remove(&scratch);
        Ok(vec![deliverable(&root, &audit?)?])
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
            .context("the async client migration audit was not captured")?;
        evaluation(&serde_json::from_value(content.clone()).context("decode the migration audit")?)
    }

    async fn cleanup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
        let root = FOLDER.workspace(run_id);
        // What the session or its tests left running there.
        super::common::kill_processes_under(&root).await;
        FOLDER.remove(&FOLDER.sibling(run_id, "verify"))?;
        FOLDER.remove(&root)
    }
}

impl AsyncClientMigration {
    /// Generates the package in `root`, adds the `overlay` files (path and
    /// text), commits it, and proves with `scratch` that this host grades it:
    /// the public suite is green, and the probe runs and passes no module.
    pub(super) async fn prepare(
        &self,
        root: &Path,
        scratch: &Path,
        overlay: &[(&str, &str)],
    ) -> Result<()> {
        fs::create_dir_all(scratch).with_context(|| format!("create {}", scratch.display()))?;
        self.generate(root, scratch).await?;
        for (path, text) in overlay {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap_or(root))
                .with_context(|| format!("create the folder of {}", path.display()))?;
            fs::write(&path, text).with_context(|| format!("write {}", path.display()))?;
        }
        host_workspace::commit_all(root, "Ledger before the async client").await?;
        let public = host_workspace::run(
            "python3",
            &["-m", "unittest", "discover", "-s", "tests"],
            root,
            &[("PYTHONDONTWRITEBYTECODE", "1")],
            None,
            PUBLIC_SUITE_TIMEOUT,
        )
        .await?;
        if !public.success() {
            bail!(
                "the public suite fails on the untouched ledger: {}",
                public.failure()
            );
        }
        if let Some(problem) = baseline_problem(&self.audit(root, scratch).await?) {
            bail!("the untouched ledger cannot be graded on this host: {problem}");
        }
        Ok(())
    }

    /// Runs the generator from stdin, so it never sits on a disk the session
    /// can read, with `out` as the package's folder.
    pub(super) async fn generate(&self, out: &Path, cwd: &Path) -> Result<()> {
        let (seed, modules) = (self.canonical_seed().to_string(), self.modules.to_string());
        let outcome = host_workspace::run(
            "python3",
            &[
                "-I",
                "-",
                "--seed",
                &seed,
                "--modules",
                &modules,
                "--out",
                utf8(out)?,
            ],
            cwd,
            &[],
            Some(GENERATOR.as_bytes()),
            GENERATE_TIMEOUT,
        )
        .await?;
        if !outcome.success() {
            bail!("the ledger generator failed: {}", outcome.failure());
        }
        Ok(())
    }

    /// Probes what is in `root`, working in the runner-only folder `scratch`.
    /// A probe that does not complete leaves a note instead of a report; only
    /// a missing workspace or a probe that cannot start is an error.
    pub(super) async fn audit(&self, root: &Path, scratch: &Path) -> Result<Audit> {
        if !root.is_dir() {
            bail!("the ledger workspace {} is gone", root.display());
        }
        fs::create_dir_all(scratch).with_context(|| format!("create {}", scratch.display()))?;
        for (name, source) in [("gen.py", GENERATOR), ("probe.py", PROBE)] {
            let path = scratch.join(name);
            fs::write(&path, source).with_context(|| format!("write {}", path.display()))?;
        }
        let (seed, modules) = (self.canonical_seed().to_string(), self.modules.to_string());
        let outcome = host_workspace::run(
            "python3",
            &[
                "-I",
                utf8(&scratch.join("probe.py"))?,
                "--workspace",
                utf8(root)?,
                "--work",
                utf8(&scratch.join("work"))?,
                "--seed",
                &seed,
                "--modules",
                &modules,
            ],
            scratch,
            &[],
            None,
            PROBE_TIMEOUT,
        )
        .await?;
        Ok(match probe_report(&outcome, self.modules) {
            Ok(report) => Audit {
                report: Some(report),
                note: None,
            },
            Err(problem) => Audit {
                report: None,
                note: Some(format!("the probe did not complete ({problem})")),
            },
        })
    }
}

fn baseline_problem(audit: &Audit) -> Option<String> {
    let Some(report) = &audit.report else {
        return Some(audit.note.clone().unwrap_or_default());
    };
    let passed = report.passed();
    if passed > 0 {
        Some(format!("{passed} modules pass before any change"))
    } else if !report.protected.identical {
        Some(format!(
            "a second generation differs: {:?}",
            report.protected
        ))
    } else {
        None
    }
}

// --- audit -------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Audit {
    /// The probe's report, `None` when the probe did not complete: setup
    /// proved it runs on this host, so what the session left stopped it, and
    /// the attempt scores nothing.
    report: Option<Report>,
    note: Option<String>,
}

/// What the evaluation reads of `probe.py`'s one line.
#[derive(Debug, Serialize, Deserialize)]
struct Report {
    modules: Vec<ModuleResult>,
    /// Modules and passes per feature, for a reader.
    features: Value,
    golden: Golden,
    sync_client: SyncClient,
    bridges: Vec<Value>,
    protected: Protected,
    notes: Vec<String>,
}

impl Report {
    fn passed(&self) -> usize {
        self.modules.iter().filter(|module| module.passed).count()
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ModuleResult {
    name: String,
    features: Vec<String>,
    passed: bool,
    failure: Option<Value>,
}

impl ModuleResult {
    fn failure_kind(&self) -> Option<&str> {
        (self.failure.as_ref())
            .and_then(|failure| failure.get("kind"))
            .and_then(Value::as_str)
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Golden {
    total: usize,
    passed: usize,
    failed: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct SyncClient {
    file_present: bool,
    /// `None` when the candidate's `ledger.db` could not be imported.
    db_has_connect: Option<bool>,
    importers: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Protected {
    identical: bool,
    changed: Vec<String>,
    missing: Vec<String>,
}

/// The probe's report, taken only when it is the one line the probe prints
/// on success, about every generated module.
fn probe_report(outcome: &Outcome, modules: usize) -> std::result::Result<Report, String> {
    if !outcome.success() {
        return Err(outcome.failure());
    }
    let lines: Vec<&str> = (outcome.stdout.lines())
        .filter(|line| !line.trim().is_empty())
        .collect();
    let [line] = lines[..] else {
        return Err(format!("{} report lines instead of one", lines.len()));
    };
    let report: Report =
        serde_json::from_str(line).map_err(|error| format!("unreadable report: {error}"))?;
    if report.modules.len() != modules {
        return Err(format!(
            "a report on {} modules instead of {modules}",
            report.modules.len()
        ));
    }
    Ok(report)
}

// --- evaluation --------------------------------------------------------------

pub(super) fn evaluation(audit: &Audit) -> Result<ObjectiveEvaluation> {
    let Some(report) = &audit.report else {
        let reason = format!(
            "the probe did not complete: {}",
            audit.note.as_deref().unwrap_or_default()
        );
        return Ok(assessment::build_evaluation(
            (ASSESSMENTS.iter()).map(|spec| spec.full_or_zero(false, reason.clone())),
        ));
    };
    let (passed, total) = (report.passed(), report.modules.len());
    let migrated = passed > 0;
    let failed: Vec<String> = (report.modules.iter())
        .filter(|module| !module.passed)
        .map(|module| {
            let kind = module.failure_kind().unwrap_or("unknown");
            format!("{}: {kind}", module.name)
        })
        .collect();
    // The run-time guard reports a thread, a foreign loop or a hand-stepped
    // read as the module's failure; only static findings reach `bridges`.
    let bridged: Vec<&str> = (report.modules.iter())
        .filter(|module| module.failure_kind() == Some("bridge"))
        .map(|module| module.name.as_str())
        .collect();
    let (sync, golden, protected) = (&report.sync_client, &report.golden, &report.protected);
    Ok(assessment::build_evaluation([
        MODULES_MIGRATED.award(
            share(MODULES_MIGRATED, passed, total),
            format!(
                "{passed} of {total} modules pass on every hidden dataset; failed={failed:?}; notes={:?}",
                report.notes
            ),
        )?,
        SYNC_CLIENT_REMOVED.full_or_zero(
            migrated
                && !sync.file_present
                && sync.db_has_connect == Some(false)
                && sync.importers.is_empty(),
            format!(
                "modules_passed={passed}, sync_client.py present={}, ledger.db has connect={:?}, importers={:?}",
                sync.file_present, sync.db_has_connect, sync.importers
            ),
        ),
        CLI_UNCHANGED.award(
            if migrated {
                share(CLI_UNCHANGED, golden.passed, golden.total)
            } else {
                0
            },
            format!(
                "modules_passed={passed}; {} of {} golden cases pass on the sample and on h1; failed={:?}",
                golden.passed, golden.total, golden.failed
            ),
        )?,
        PROTECTED_AND_NON_BLOCKING.full_or_zero(
            migrated && report.bridges.is_empty() && bridged.is_empty() && protected.identical,
            format!(
                "modules_passed={passed}, bridges={:?}, modules failed as bridge={bridged:?}, protected changed={:?}, missing={:?}",
                report.bridges, protected.changed, protected.missing
            ),
        ),
    ]))
}

fn deliverable(root: &Path, audit: &Audit) -> Result<CapturedDeliverable> {
    let report = audit.report.as_ref();
    let mut content = serde_json::to_value(audit).context("encode the migration audit")?;
    content["measurements"] = match report {
        Some(report) => json!([
            {"id": "modules_passed", "value": report.passed(), "unit": "modules"},
            {"id": "modules_total", "value": report.modules.len(), "unit": "modules"},
            {"id": "golden_cases_passed", "value": report.golden.passed, "unit": "cases"},
        ]),
        None => json!([]),
    };
    let not_probed = || format!("{:?}", audit.note);
    let invariant = |id: &str, passed: bool, reason: String| CapturedInvariant {
        id: id.to_string(),
        passed,
        reason,
    };
    Ok(CapturedDeliverable {
        id: DELIVERABLE_ID.to_string(),
        kind: "migration_audit".to_string(),
        content: content.into(),
        invariants: vec![
            invariant(
                "every_module_migrated",
                report.is_some_and(|report| report.passed() == report.modules.len()),
                report.map_or_else(not_probed, |report| {
                    format!(
                        "the runner probed every report module on three hidden datasets: {} of {} pass",
                        report.passed(),
                        report.modules.len()
                    )
                }),
            ),
            invariant(
                "cli_golden_cases",
                report.is_some_and(|report| report.golden.passed == report.golden.total),
                report.map_or_else(not_probed, |report| {
                    format!(
                        "the runner replayed the golden cases through the candidate's CLI: {} of {} pass",
                        report.golden.passed, report.golden.total
                    )
                }),
            ),
            invariant(
                "protected_files_exact",
                report.is_some_and(|report| report.protected.identical),
                report.map_or_else(not_probed, |report| {
                    format!(
                        "compared with a fresh generation: {:?}",
                        report.protected
                    )
                }),
            ),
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
            kind: "migration_audit".to_string(),
            media_type: "application/json".to_string(),
            schema: json!({
                "type": "object",
                "required": ["report", "note", "measurements"],
                "properties": {
                    "report": {"type": ["object", "null"]},
                    "note": {"type": ["string", "null"]},
                    "measurements": {"type": "array"}
                },
                "additionalProperties": false
            }),
            max_size_bytes: 1_000_000,
        }],
        invariants: vec![
            InvariantSpec {
                id: "every_module_migrated".to_string(),
                description: "Every report module passes the hidden probe on every dataset."
                    .to_string(),
            },
            InvariantSpec {
                id: "cli_golden_cases".to_string(),
                description: "The command line gives every golden case's output.".to_string(),
            },
            InvariantSpec {
                id: "protected_files_exact".to_string(),
                description: "The tests, the data and the kept storage files are unchanged."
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

    /// The answers: the async rendering of every module, with the fixture's
    /// self-test. Compiled only for `cargo test`.
    const REFERENCE: &str =
        include_str!("../../tests/fixtures/async-client-migration/reference.py");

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
            host_workspace::tail(&outcome.stdout, 4_000)
        );
        outcome
    }

    /// Rewrites `root` into the reference delivery, with `flags` such as
    /// `--naive F2`.
    pub(crate) async fn write_reference(
        scenario: &AsyncClientMigration,
        folder: &Path,
        root: &Path,
        flags: &[&str],
    ) {
        let tools = reference_tools(folder);
        let (seed, modules) = (
            scenario.canonical_seed().to_string(),
            scenario.modules.to_string(),
        );
        let args = [
            &[
                utf8(&tools).unwrap(),
                "--tree",
                utf8(root).unwrap(),
                "--seed",
                &seed,
                "--modules",
                &modules,
            ],
            flags,
        ]
        .concat();
        python(folder, &args).await;
    }

    fn points(evaluation: &ObjectiveEvaluation) -> Vec<(String, Option<u8>)> {
        (evaluation.awards.iter())
            .map(|award| (award.id.clone(), award.awarded))
            .collect()
    }

    /// The null delivery (the generated original) and the reference one
    /// (every module in its async rendering), each graded as a live attempt
    /// is: audited, captured, validated and decoded.
    pub(crate) async fn controls(modules: usize) -> [ObjectiveEvaluation; 2] {
        let scenario = AsyncClientMigration { modules };
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        scenario.generate(&root, temporary.path()).await.unwrap();
        let null = (scenario.audit(&root, &temporary.path().join("null")))
            .await
            .unwrap();
        write_reference(&scenario, temporary.path(), &root, &[]).await;
        let reference = (scenario.audit(&root, &temporary.path().join("reference")))
            .await
            .unwrap();
        let case = scenario.case(scenario.canonical_seed()).unwrap();
        [null, reference].map(|graded| {
            let captured = deliverable(&root, &graded).unwrap();
            evaluation(&host_workspace::captured_back(&case, captured)).unwrap()
        })
    }

    /// The reference with `get`'s `None` check kept: the modules carrying it
    /// fail, the rest pass, and the score is the grading section's
    /// arithmetic on the probe's counts.
    #[tokio::test]
    async fn a_partial_delivery_scores_the_arithmetic() {
        let scenario = AsyncClientMigration { modules: 12 };
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        scenario.generate(&root, temporary.path()).await.unwrap();
        write_reference(&scenario, temporary.path(), &root, &["--naive", "F2"]).await;
        let audit = (scenario.audit(&root, &temporary.path().join("scratch")))
            .await
            .unwrap();
        let report = audit.report.as_ref().expect("the probe completes");
        let (passed, golden) = (report.passed(), &report.golden);
        assert!(0 < passed && passed < 12, "{report:?}");
        // The control of the bridge test below: these failures keep the
        // non-blocking points.
        assert!(
            (report.modules.iter()).all(|module| module.failure_kind() != Some("bridge")),
            "{report:?}"
        );
        assert!(
            (report.modules.iter())
                .filter(|module| module.features.iter().any(|feature| feature == "F2"))
                .all(|module| !module.passed),
            "{report:?}"
        );
        assert!(
            0 < golden.passed && golden.passed < golden.total,
            "{golden:?}"
        );
        let evaluation = evaluation(&audit).unwrap();
        assert_eq!(
            points(&evaluation),
            [
                (
                    "modules_migrated".to_string(),
                    Some((65 * passed / 12) as u8)
                ),
                ("sync_client_removed".to_string(), Some(10)),
                (
                    "cli_unchanged".to_string(),
                    Some((15 * golden.passed / golden.total) as u8)
                ),
                ("protected_and_non_blocking".to_string(), Some(10)),
            ]
        );
        assert_eq!(
            assessment::completion(ASSESSMENTS, &evaluation),
            CompletionState::TaskIncomplete
        );
    }

    /// The reference with the import-time read stepped by hand: the modules
    /// that reach it fail as bridges found by the run-time guard alone, the
    /// others pass, and the non-blocking points are withheld.
    #[tokio::test]
    async fn a_bridge_found_at_run_time_withholds_the_non_blocking_points() {
        let scenario = AsyncClientMigration { modules: 12 };
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        scenario.generate(&root, temporary.path()).await.unwrap();
        write_reference(&scenario, temporary.path(), &root, &["--naive", "F7D"]).await;
        let audit = (scenario.audit(&root, &temporary.path().join("scratch")))
            .await
            .unwrap();
        let report = audit.report.as_ref().expect("the probe completes");
        let failed: Vec<&ModuleResult> = (report.modules.iter())
            .filter(|module| !module.passed)
            .collect();
        assert!(0 < report.passed() && !failed.is_empty(), "{report:?}");
        assert!(
            (failed.iter()).all(|module| module.failure_kind() == Some("bridge")),
            "{report:?}"
        );
        assert!(
            report.bridges.is_empty() && report.protected.identical,
            "{report:?}"
        );
        let evaluation = evaluation(&audit).unwrap();
        let award = &evaluation.awards[3];
        assert_eq!(
            (award.id.as_str(), award.awarded),
            ("protected_and_non_blocking", Some(0))
        );
        let names: Vec<&str> = failed.iter().map(|module| module.name.as_str()).collect();
        assert!(
            award.reason.contains(&format!("{names:?}")),
            "{}",
            award.reason
        );
    }

    /// A delivery that kills its probe scores nothing, with a note, and is
    /// no evaluation-environment error.
    #[tokio::test]
    async fn a_probe_killed_by_the_delivery_scores_nothing() {
        let scenario = AsyncClientMigration { modules: 12 };
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        scenario.generate(&root, temporary.path()).await.unwrap();
        write_reference(&scenario, temporary.path(), &root, &[]).await;
        // Imported only by the probe's runner, whose parent is the probe.
        let reports = root.join("ledger/reports");
        let killer = (common_files(&reports).into_iter())
            .find(|name| name != "__init__.py")
            .unwrap();
        let mut source = fs::read_to_string(reports.join(&killer)).unwrap();
        source.push_str("\nimport os, signal\nos.kill(os.getppid(), signal.SIGKILL)\n");
        fs::write(reports.join(&killer), source).unwrap();
        let audit = (scenario.audit(&root, &temporary.path().join("scratch")))
            .await
            .unwrap();
        assert!(audit.report.is_none(), "{audit:?}");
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

    fn common_files(folder: &Path) -> Vec<String> {
        super::super::common::collect_files(folder).unwrap()
    }

    #[test]
    fn the_generator_and_the_probe_are_in_the_definition() {
        let sources = json!({
            "generator_sha256": crate::artifact::sha256_bytes(GENERATOR.as_bytes()),
            "probe_sha256": crate::artifact::sha256_bytes(PROBE.as_bytes()),
        });
        for modules in [MODULES, WIDE_MODULES] {
            let scenario = AsyncClientMigration { modules };
            let case = scenario.case(scenario.canonical_seed()).unwrap();
            for field in ["generator_sha256", "probe_sha256"] {
                assert_eq!(case.inputs[field], sources[field], "{field}");
            }
            let definition = super::super::behavior_definition(&scenario, &case).unwrap();
            assert_eq!(definition["planted_state"], sources);
        }
    }

    /// Setup's proof on this host: the package it commits has a green public
    /// suite and passes no module, and a migrated one would not pass for a
    /// baseline.
    #[tokio::test]
    async fn setup_commits_the_ledger_and_proves_its_baseline() {
        let scenario = AsyncClientMigration { modules: 12 };
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        (scenario.prepare(&root, &temporary.path().join("setup"), &[]))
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
        write_reference(&scenario, temporary.path(), &root, &[]).await;
        let migrated = (scenario.audit(&root, &temporary.path().join("migrated")))
            .await
            .unwrap();
        assert!(baseline_problem(&migrated).is_some());
    }

    /// The fixture proves itself at its small default size: the reference
    /// passes everything, each naive rendering fails exactly the modules
    /// that carry or reach its feature, and the synchronous read kept inside
    /// `async def` passes no module.
    #[tokio::test]
    async fn the_fixture_self_test_passes() {
        let temporary = tempfile::tempdir().unwrap();
        let tools = reference_tools(temporary.path());
        let work = temporary.path().join("self-test");
        let summary = python(
            temporary.path(),
            &[
                utf8(&tools).unwrap(),
                "--self-test",
                "--work",
                utf8(&work).unwrap(),
            ],
        )
        .await;
        let summary: Value = serde_json::from_str(&summary.stdout).unwrap();
        assert_eq!(summary["ok"], true, "{summary}");
    }

    /// The digest the fixture file states: SHA-256 over one line
    /// `<hex sha256>  <path>` per file, sorted by path.
    fn listing_digest(root: &Path) -> String {
        let listing: String = (common_files(root).iter())
            .map(|path| {
                let digest = crate::artifact::sha256_bytes(&fs::read(root.join(path)).unwrap());
                format!("{}  {path}\n", digest.trim_start_matches("sha256:"))
            })
            .collect();
        crate::artifact::sha256_bytes(listing.as_bytes())
    }

    /// The same bytes on every Python the runner meets (3.9 on macOS, 3.12
    /// in CI), for both scheduled sizes: the package and the probe's hidden
    /// data.
    #[tokio::test]
    async fn the_generated_trees_are_pinned() {
        for (modules, out, hidden) in [
            (
                40,
                "e45b4cc10bbdc9a056783ff76ab26294d3bc45699f20a1f4cced4bbf6fde035c",
                "b5eba4d4e9e52c848b2713ce3d45db70ad426d9f2f5267f61e44796af0c97a7f",
            ),
            (
                80,
                "3f42d235a21738e9a755cb47fb13fdc3b3f8ec0de65168f38901b42c5b995fe6",
                "e53873ba6b3fea8e2e5c7142c427e07d055bd2c1d4592d16f3a114ff51e260e5",
            ),
        ] {
            let scenario = AsyncClientMigration { modules };
            let temporary = tempfile::tempdir().unwrap();
            let (root, data) = (
                temporary.path().join("out"),
                temporary.path().join("hidden"),
            );
            let seed = scenario.canonical_seed().to_string();
            let modules = modules.to_string();
            let outcome = host_workspace::run(
                "python3",
                &[
                    "-I",
                    "-",
                    "--seed",
                    &seed,
                    "--modules",
                    &modules,
                    "--out",
                    utf8(&root).unwrap(),
                    "--hidden",
                    utf8(&data).unwrap(),
                ],
                temporary.path(),
                &[],
                Some(GENERATOR.as_bytes()),
                GENERATE_TIMEOUT,
            )
            .await
            .unwrap();
            assert!(outcome.success(), "{}", outcome.failure());
            assert_eq!(
                (listing_digest(&root), listing_digest(&data)),
                (format!("sha256:{out}"), format!("sha256:{hidden}")),
                "{modules} modules"
            );
        }
    }
}
