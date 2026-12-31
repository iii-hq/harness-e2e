//! `lookout_build` — build an observability product as iii workers, one per
//! domain, in 90 minutes, graded on hidden cases the runner never holds.
//! `HARNESS_E2E_LOOKOUT_LEVEL=L4` asks for the whole product, in 240 minutes;
//! `R2` plants a working product of the default's domains with defects in it,
//! to find and repair in 60. `U2` and `U4` are the default and `L4` with a
//! message that leaves the split and the languages to the agent.
//!
//! The runner and the grader meet in two folders. Setup refuses to start
//! unless the grader's `grader.json` names the same seed, answer key and
//! revision as this runner; it then plants the seed and starts the clock. At
//! the level's limit, or when the turn ends before that, one snapshot of the
//! agent's folder goes to the out folder. `capture` waits for the grader's
//! `result.json`; `evaluate` is a pure function of that capture.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::future::Future;
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{oneshot, OnceCell};

use crate::context::E2eContext;
use crate::report::EvaluationDimension;

use super::assessment::{self, AssessmentSpec};
use super::host_workspace::{self, utf8, HostFolder};
use super::{
    async_trait, ArtifactExpectation, Capability, CapturedDeliverable, DeliverableContract,
    ExecutionPolicy, ObjectiveEvaluation, ProvenanceEvidence, Scenario, ScenarioCase,
    ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "lookout_build";
const DELIVERABLE_ID: &str = "lookout_grade";
const FOLDER: HostFolder = HostFolder("harness-e2e-lookout-build");

/// From the snapshot: the grader's container may run 65 of them.
const RESULT_WAIT: Duration = Duration::from_secs(70 * 60);
const POLL: Duration = Duration::from_secs(5);
const TAR_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The grader refuses more.
const MAX_TAR: u64 = 1 << 30;
const MAX_COMPOSE: u64 = 1 << 20;
const MAX_SOURCE: u64 = 1 << 20;
const LEFT_OUT: [&str; 7] = [
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".iii",
    ".worktrees",
];
/// Opening a FIFO without it blocks until someone writes there.
const O_NONBLOCK: i32 = if cfg!(target_os = "linux") {
    0o4000
} else {
    0x4
};

const CI: &str = include_str!("../../scripts/lookout/ci.json");
const LEVEL_VARIABLE: &str = "HARNESS_E2E_LOOKOUT_LEVEL";

/// A slice of the product: its time, the three files of the seed it cuts, the
/// product the agent starts from, if any, and what is scored.
#[derive(Debug)]
struct Level {
    id: &'static str,
    minutes: u64,
    task: &'static str,
    functions: &'static [u8],
    cases: &'static [u8],
    product: &'static [(&'static str, &'static [u8])],
    assessments: &'static [AssessmentSpec],
}

static C2: Level = Level {
    id: "C2",
    minutes: 90,
    task: include_str!("../../tests/fixtures/lookout-c2/TASK.md"),
    functions: include_bytes!("../../tests/fixtures/lookout-c2/contract/functions.json"),
    cases: include_bytes!("../../tests/fixtures/lookout-c2/tests/public/cases.json"),
    product: &[],
    assessments: ASSESSMENTS,
};
static L4: Level = Level {
    id: "L4",
    minutes: 240,
    task: include_str!("../../tests/fixtures/lookout-l4/TASK.md"),
    functions: include_bytes!("../../scripts/lookout/seed/contract/functions.json"),
    cases: include_bytes!("../../scripts/lookout/seed/tests/public/cases.json"),
    product: &[],
    assessments: ASSESSMENTS,
};
static R2: Level = Level {
    id: "R2",
    minutes: 60,
    task: include_str!("../../tests/fixtures/lookout-r2/TASK.md"),
    functions: include_bytes!("../../tests/fixtures/lookout-c2/contract/functions.json"),
    cases: include_bytes!("../../tests/fixtures/lookout-c2/tests/public/cases.json"),
    product: PRODUCT,
    assessments: REPAIR_ASSESSMENTS,
};
/// `C2` without the rule of the split and the languages in its message. Its
/// answer key has one more area of hidden cases.
static U2: Level = Level {
    id: "U2",
    task: include_str!("../../tests/fixtures/lookout-u2/TASK.md"),
    ..C2
};
/// `L4` without that rule.
static U4: Level = Level {
    id: "U4",
    task: include_str!("../../tests/fixtures/lookout-u4/TASK.md"),
    ..L4
};

/// The level this process runs, or why its variable names none.
static CHOSEN: LazyLock<Result<&'static Level, String>> = LazyLock::new(|| {
    let value = std::env::var_os(LEVEL_VARIABLE).unwrap_or_default();
    Level::named(&value.to_string_lossy()).map_err(|error| error.to_string())
});

/// The default stands in for a wrong value where no error can be returned:
/// setup refuses it before the subject starts.
fn chosen() -> &'static Level {
    CHOSEN.as_ref().copied().unwrap_or(&C2)
}

impl Level {
    fn named(value: &str) -> Result<&'static Self> {
        match value {
            "" | "C2" => Ok(&C2),
            "L4" => Ok(&L4),
            "R2" => Ok(&R2),
            "U2" => Ok(&U2),
            "U4" => Ok(&U4),
            _ => bail!(
                "{LEVEL_VARIABLE} is {value:?}: it takes C2, L4, R2, U2 or U4, and C2 is the default"
            ),
        }
    }

    fn time(&self) -> Duration {
        Duration::from_secs(self.minutes * 60)
    }

    /// The seed as the agent gets it.
    fn seed(&self) -> Vec<(&'static str, &'static [u8])> {
        let mut seed = SHARED.to_vec();
        seed.extend([
            ("TASK.md", self.task.as_bytes()),
            ("contract/functions.json", self.functions),
            ("tests/public/cases.json", self.cases),
        ]);
        seed.extend(self.product);
        seed
    }

    /// The commit of the answer key.
    fn store(&self) -> Value {
        let ci = ci();
        if ci["level"] == self.id {
            ci["store"]["cases"]["commit"].clone()
        } else {
            ci["levels"][self.id]["cases"]["commit"].clone()
        }
    }

    /// The share of the hidden cases the seed itself passes, at a level that
    /// starts from a product.
    fn baseline(&self) -> Option<f64> {
        ci()["levels"][self.id]["baseline"].as_f64()
    }

    fn inputs(&self) -> Value {
        json!({
            "task": "lookout-build",
            "level": self.id,
            "minutes": self.minutes,
            "seed_sha256": seed_digest(self),
        })
    }

    /// What the definition digest covers beside the prompt.
    fn planted(&self) -> Value {
        let sha256 = crate::artifact::sha256_bytes;
        // The default level reads `ci.json` as it was before `levels`, so its
        // definition is still the one of its earlier runs. A test holds
        // `levels` last: a key after it would be left out too.
        let ci = match CI.split_once(",\n  \"levels\":") {
            Some((before, _)) if self.id == C2.id => format!("{before}\n}}\n"),
            _ => CI.to_string(),
        };
        json!({
            "seed_sha256": self
                .seed()
                .into_iter()
                .map(|(path, bytes)| (path.to_string(), json!(sha256(bytes))))
                .collect::<serde_json::Map<_, _>>(),
            "ci_sha256": sha256(ci.as_bytes()),
        })
    }
}

macro_rules! files {
    ($root:literal: $($path:literal,)+) => {
        &[$(($path, include_bytes!(concat!("../../", $root, $path)) as &[u8]),)+]
    };
}
/// The files of the seed every level gets.
const SHARED: &[(&str, &[u8])] = files! {
    "scripts/lookout/seed/":
    "PRODUCT.md",
    "examples/ack_incident.json",
    "examples/check_watches.json",
    "examples/describe_model.json",
    "examples/dispatch_alerts.json",
    "examples/eval_instant.json",
    "examples/eval_range.json",
    "examples/find_series.json",
    "examples/get_view.json",
    "examples/ingest_event.json",
    "examples/list_alert_groups.json",
    "examples/list_incidents.json",
    "examples/list_label_values.json",
    "examples/load_rules.json",
    "examples/post_alerts.json",
    "examples/push_lines.json",
    "examples/put_silence.json",
    "examples/put_watch.json",
    "examples/render_notification.json",
    "examples/render_panels.json",
    "examples/run_rules.json",
    "examples/save_view.json",
    "examples/score_windows.json",
    "examples/search_lines.json",
    "examples/set_pipeline.json",
    "examples/set_rotation.json",
    "examples/set_routing.json",
    "examples/who_is_on_call.json",
    "examples/write_samples.json",
    "model/MODEL_CARD.md",
    "model/anomaly.joblib",
    "model/features.py",
    "run-public-tests",
};
/// The product with defects that `R2` starts from.
const PRODUCT: &[(&str, &[u8])] = files! {
    "tests/fixtures/lookout-r2/":
    "worker-compose.yaml",
    "workers/lookout-anomaly/README.md",
    "workers/lookout-anomaly/iii.worker.yaml",
    "workers/lookout-anomaly/pyproject.toml",
    "workers/lookout-anomaly/requirements.txt",
    "workers/lookout-anomaly/src/__init__.py",
    "workers/lookout-anomaly/src/main.py",
    "workers/lookout-metrics/go.mod",
    "workers/lookout-metrics/go.sum",
    "workers/lookout-metrics/iii.worker.yaml",
    "workers/lookout-metrics/main.go",
    "workers/lookout-metrics/rules.go",
    "workers/lookout-metrics/scripts/start.sh",
    "workers/lookout-metrics/space.go",
    "workers/lookout-metrics/validate.go",
};

const LEVEL_PASSED: AssessmentSpec = AssessmentSpec::gate_in(
    "level_passed",
    10,
    "Does the delivery reach the level's pass mark: every function registered, each area of hidden cases at 0.7 or more, and each domain in a worker of its own and in a runtime with a ready library for its work?",
    EvaluationDimension::Deliverable,
)
.labeled("The level's pass mark is reached");
const BEHAVIOUR: AssessmentSpec = AssessmentSpec::scored_in(
    "behaviour",
    60,
    "How many of the hidden cases does the delivered folder pass, started on a clean engine? Points for the mean pass rate of the level's areas.",
    EvaluationDimension::Deliverable,
)
.labeled("Hidden cases pass");
const SPLIT: AssessmentSpec = AssessmentSpec::scored_in(
    "split",
    15,
    "Does each domain have a worker of its own that still answers while the other domain is stopped? Points for the share of the domains.",
    EvaluationDimension::StructuralIntegrity,
)
.labeled("One worker per domain");
const LANGUAGE: AssessmentSpec = AssessmentSpec::scored_in(
    "language",
    15,
    "Is each domain built in a runtime with a ready library for its work, and do the cases only such a library answers pass? Points for the share of the domains.",
    EvaluationDimension::StructuralIntegrity,
)
.labeled("Each domain in a fitting language");
const ASSESSMENTS: &[AssessmentSpec] = &[LEVEL_PASSED, BEHAVIOUR, SPLIT, LANGUAGE];

const MARK: f64 = 0.7;
const REPAIR_MARK: AssessmentSpec = AssessmentSpec::gate_in(
    "repair_mark",
    10,
    "Is the net gain at least 0.7 of the gain a full repair makes? What the delivery breaks itself counts against what it repairs.",
    EvaluationDimension::Deliverable,
)
.labeled("The repair mark is reached");
const REPAIRED: AssessmentSpec = AssessmentSpec::scored_in(
    "repaired",
    90,
    "How much of what the planted defects broke does the delivered folder repair, started on a clean engine? Points for the gain in the mean pass rate of the hidden cases over the product as it was handed out, as a share of the gain a full repair makes.",
    EvaluationDimension::Deliverable,
)
.labeled("What the defects broke is repaired");
const REPAIR_ASSESSMENTS: &[AssessmentSpec] = &[REPAIR_MARK, REPAIRED];
const SEED_LINES_KEPT: &str = "seed_lines_kept";

/// Where the launcher put the grader's side.
struct Handoff {
    result: PathBuf,
    out: PathBuf,
    compose: PathBuf,
}

impl Handoff {
    fn from_env() -> Result<Self> {
        let path = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .with_context(|| {
                    format!(
                        "{name} is not set: `{ID}` runs only where the campaign starts its grader"
                    )
                })
        };
        let handoff = Self {
            result: path("HARNESS_E2E_LOOKOUT_RESULT_DIR")?,
            out: path("HARNESS_E2E_LOOKOUT_OUT_DIR")?,
            compose: path("HARNESS_E2E_LOOKOUT_COMPOSE_FILE")?,
        };
        // The snapshot removes whatever is there.
        ensure!(
            handoff.out.ends_with("lookout"),
            "HARNESS_E2E_LOOKOUT_OUT_DIR is not a folder named lookout: {}",
            handoff.out.display()
        );
        Ok(handoff)
    }
}

/// What became of the one snapshot of a run.
#[derive(Debug, Clone, PartialEq)]
enum Snapshot {
    HandedIn {
        sha256: String,
        at: Instant,
        seed_lines_kept: Option<f64>,
    },
    /// The subject's own doing, so a counted 0.
    Refused(String),
    HostFault(String),
}

struct Run {
    level: &'static Level,
    handoff: Handoff,
    work: PathBuf,
    stack_t0: Vec<u8>,
    fired: AtomicBool,
    /// Dropping it ends the timer's sleep.
    timer: Mutex<Option<oneshot::Sender<()>>>,
    snapshot: OnceCell<Snapshot>,
}

static RUNS: LazyLock<Mutex<HashMap<String, Arc<Run>>>> = LazyLock::new(Mutex::default);

fn run_of(run_id: &str) -> Option<Arc<Run>> {
    RUNS.lock().unwrap().get(run_id).cloned()
}

impl Run {
    fn new(level: &'static Level, handoff: Handoff, work: PathBuf) -> Result<Self> {
        let stack_t0 = read_compose(&handoff.compose)?;
        Ok(Self {
            level,
            handoff,
            work,
            stack_t0,
            fired: AtomicBool::new(false),
            timer: Mutex::new(None),
            snapshot: OnceCell::new(),
        })
    }

    /// Cuts the subject after `time`: `stop` and the snapshot start together.
    fn start_timer(
        self: &Arc<Self>,
        time: Duration,
        stop: impl Future<Output = ()> + Send + 'static,
    ) {
        let (keep, canceled) = oneshot::channel::<()>();
        *self.timer.lock().unwrap() = Some(keep);
        let run = Arc::clone(self);
        tokio::spawn(async move {
            tokio::select! {
                _ = canceled => return,
                () = tokio::time::sleep(time) => {}
            }
            run.fired.store(true, Ordering::SeqCst);
            tokio::join!(stop, run.snapshot());
        });
    }

    /// Ends the timer's sleep; a snapshot it already began goes on.
    fn cancel_timer(&self) {
        self.timer.lock().unwrap().take();
    }

    /// The run's one snapshot: taken by the first caller, awaited by the others.
    async fn snapshot(self: &Arc<Self>) -> &Snapshot {
        self.snapshot
            .get_or_init(|| async {
                let run = Arc::clone(self);
                let handle = tokio::runtime::Handle::current();
                match tokio::task::spawn_blocking(move || hand_in(&run, &handle)).await {
                    Ok(Ok((sha256, seed_lines_kept))) => Snapshot::HandedIn {
                        sha256,
                        at: Instant::now(),
                        seed_lines_kept,
                    },
                    Ok(Err(error)) if of_the_host(&error) => {
                        Snapshot::HostFault(format!("{error:#}"))
                    }
                    Ok(Err(error)) => Snapshot::Refused(format!("{error:#}")),
                    Err(error) => Snapshot::HostFault(error.to_string()),
                }
            })
            .await
    }

    /// What `capture` hands to `evaluate`: the grader's result, or the zero
    /// the runner makes when nothing was handed in.
    async fn graded(self: &Arc<Self>, wait: Duration, poll: Duration) -> Result<Value> {
        self.cancel_timer();
        let mut kept = None;
        let mut content = match self.snapshot().await {
            Snapshot::HostFault(error) => bail!("the snapshot could not be taken: {error}"),
            Snapshot::Refused(why) => json!({
                "result": nothing_handed_in(self.level), "snapshot_sha256": "", "note": why,
            }),
            Snapshot::HandedIn {
                sha256,
                at,
                seed_lines_kept,
            } => {
                kept = *seed_lines_kept;
                let (result, note) =
                    match wait_for_result(&self.handoff.result, *at + wait, poll).await {
                        Ok(result) => (result, String::new()),
                        Err(error) => (Value::Null, format!("{error:#}")),
                    };
                json!({"result": result, "snapshot_sha256": sha256, "note": note})
            }
        };
        let mut measurements = match grade(self.level, &content) {
            Ok(grade) => vec![
                json!({"id": "built", "value": grade.built, "unit": "ratio"}),
                json!({"id": "split_score", "value": grade.split_score, "unit": "ratio"}),
                json!({"id": "language_score", "value": grade.language_score, "unit": "ratio"}),
                json!({"id": "grader_seconds", "value": grade.grader.seconds, "unit": "s"}),
            ],
            Err(_) => Vec::new(),
        };
        measurements.extend(
            kept.map(|kept| json!({"id": SEED_LINES_KEPT, "value": kept, "unit": "ratio"})),
        );
        content["measurements"] = measurements.into();
        Ok(content)
    }
}

pub struct LookoutBuild;

#[async_trait]
impl Scenario for LookoutBuild {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Build an observability product as workers")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("Build a product that stores metrics and scores anomalies from its written description and contract of 11 functions, as one iii Worker per domain, each in a language with a ready library for the work, within 90 minutes. A clean engine then starts the delivery and hidden cases call it.")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("An agent can turn a product description into several iii Workers that work together and give the right answers on inputs it never saw. If it fails, larger products built with agents come out incomplete, wrong or as one tangled Worker.")
    }

    fn canonical_seed_only(&self) -> bool {
        true
    }

    fn grades_cut_subjects(&self) -> bool {
        true
    }

    fn evaluates_failed_subjects(&self) -> bool {
        true
    }

    fn subject_deadline(&self, run_id: &str) -> Option<String> {
        let run = run_of(run_id)?;
        run.fired.load(Ordering::SeqCst).then(|| {
            format!(
                "the subject did not finish within {} minutes",
                run.level.minutes
            )
        })
    }

    fn case(&self, _seed: u64) -> Result<ScenarioCase> {
        ScenarioCase::new(
            ID,
            self.canonical_seed(),
            chosen().inputs(),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::IiiFunctions,
                Capability::IiiCompose,
                Capability::IiiWorkers,
                Capability::E2eFilesystem,
                Capability::E2eShell,
                Capability::Python3,
                Capability::Git,
            ],
            DeliverableContract {
                artifacts: vec![ArtifactExpectation {
                    id: DELIVERABLE_ID.to_string(),
                    kind: "lookout_grade".to_string(),
                    media_type: "application/json".to_string(),
                    // `result` is free: `evaluate` says what is wrong with one.
                    schema: json!({
                        "type": "object",
                        "required": ["result", "snapshot_sha256", "note", "measurements"],
                        "properties": {
                            "snapshot_sha256": {"type": "string"},
                            "note": {"type": "string"},
                            "measurements": {"type": "array"}
                        }
                    }),
                    max_size_bytes: 1 << 20,
                }],
                provenance_required: true,
                capture_before_cleanup: true,
                ..Default::default()
            },
        )
    }

    fn planted_state(&self, _run_id: &str) -> Option<Value> {
        Some(chosen().planted())
    }

    fn grader_revision(&self) -> u32 {
        ci()["grader"]
            .as_u64()
            .and_then(|revision| revision.try_into().ok())
            .expect("scripts/lookout/ci.json names a grader revision")
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        ScenarioSpec {
            id: ID,
            prompt: chosen().task.to_string(),
            filesystem_root: Some(FOLDER.workspace(run_id)),
            execution: ExecutionPolicy {
                max_turns: None,
                max_output_tokens: None,
                max_total_tokens: None,
                stuck_timeout_seconds: 3_600,
                max_validation_retries: None,
            },
            denied_functions: &[],
            criteria: assessment::criteria(chosen().assessments),
        }
    }

    async fn setup(&self, context: &E2eContext, run_id: &str) -> Result<()> {
        let level = CHOSEN.clone().map_err(anyhow::Error::msg)?;
        let handoff = Handoff::from_env()?;
        check_grader(level, &handoff.result)?;
        check_unused(&handoff)?;
        let work = FOLDER.workspace(run_id);
        FOLDER.remove(&work)?;
        plant(level, &work).await?;
        let run = Arc::new(Run::new(level, handoff, work)?);
        let client = context.client().clone();
        let session_id = format!("e2e_{run_id}");
        run.start_timer(level.time(), async move {
            for _ in 0..10 {
                let stopped = client
                    .call(iii_sdk::protocol::CallRequest {
                        function_id: "harness::stop".into(),
                        payload: json!({"session_id": session_id}),
                        action: None,
                        timeout_ms: Some(10_000),
                    })
                    .await;
                match stopped {
                    Ok(_) => break,
                    Err(error) => {
                        tracing::warn!(session_id, %error, "harness::stop failed at the deadline")
                    }
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        RUNS.lock().unwrap().insert(run_id.to_string(), run);
        Ok(())
    }

    async fn after_dialogue(&self, _context: &E2eContext, run_id: &str, _session_id: &str) {
        if let Some(run) = run_of(run_id) {
            run.cancel_timer();
        }
    }

    async fn capture(
        &self,
        _context: &E2eContext,
        _observation: &ScenarioObservation,
        run_id: &str,
    ) -> Result<Vec<CapturedDeliverable>> {
        let run = run_of(run_id).context("setup recorded no run")?;
        let content = run.graded(RESULT_WAIT, POLL).await?;
        Ok(vec![deliverable(&run.work, content)])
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
            .context("the grader's result was not captured")?;
        evaluation(chosen(), content)
    }

    async fn cleanup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
        if let Some(run) = RUNS.lock().unwrap().remove(run_id) {
            run.cancel_timer();
        }
        Ok(())
    }
}

// --- setup -------------------------------------------------------------------

fn ci() -> Value {
    serde_json::from_str(CI).expect("scripts/lookout/ci.json is JSON")
}

/// Refuses a grader of another level, seed, answer key or revision.
fn check_grader(level: &Level, result: &Path) -> Result<()> {
    let path = result.join("grader.json");
    let bytes = fs::read(&path).with_context(|| {
        format!(
            "no grader is ready: `{ID}` runs only where the campaign starts one ({})",
            path.display()
        )
    })?;
    let found: Value =
        serde_json::from_slice(&bytes).with_context(|| format!("read {}", path.display()))?;
    for (key, own) in [
        ("schema", json!(1)),
        ("level", json!(level.id)),
        ("store", level.store()),
        ("grader", ci()["grader"].clone()),
        ("seed", json!(seed_digest(level))),
    ] {
        ensure!(
            found[key] == own,
            "the grader's {key} is {} and this runner's is {own}: they come from different versions of the test",
            found[key]
        );
    }
    Ok(())
}

/// The grader takes one delivery per job: a second attempt in the same job
/// would be scored from the first one's result. The runner also proves that
/// it can write the out folder while the subject has not run: a hand-in that
/// cannot be written later is then the subject's doing, and its zero.
fn check_unused(handoff: &Handoff) -> Result<()> {
    ensure!(
        !handoff.out.join("ready").exists() && !handoff.result.join("result.json").exists(),
        "the grader of this job already has a delivery: `{ID}` runs once per job"
    );
    let probe = handoff.out.join(".probe");
    fs::create_dir_all(&handoff.out)
        .and_then(|()| fs::write(&probe, b""))
        .and_then(|()| fs::remove_file(&probe))
        .with_context(|| format!("the runner cannot write {}", handoff.out.display()))
}

async fn plant(level: &Level, work: &Path) -> Result<()> {
    for (path, bytes) in level.seed() {
        let path = work.join(path);
        fs::create_dir_all(path.parent().context("a seed file has a folder")?)?;
        fs::write(&path, bytes).with_context(|| format!("write {}", path.display()))?;
    }
    fs::set_permissions(
        work.join("run-public-tests"),
        fs::Permissions::from_mode(0o755),
    )?;
    host_workspace::commit_all(work, "Start").await?;
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// The digest both sides use for a set of files: the sha256 over one
/// `name\0sha256(file)` line per file, sorted by name.
fn digest(files: &BTreeMap<&str, String>) -> String {
    let lines = files
        .iter()
        .fold(String::new(), |mut lines, (name, sha256)| {
            let _ = writeln!(lines, "{name}\0{sha256}");
            lines
        });
    hex(lines.as_bytes())
}

fn seed_digest(level: &Level) -> String {
    digest(
        &(level.seed().into_iter())
            .map(|(path, bytes)| (path, hex(bytes)))
            .collect(),
    )
}

// --- the snapshot ------------------------------------------------------------

/// A fault of the host that no `io::Error` says.
#[derive(Debug)]
struct HostFault(String);

impl std::fmt::Display for HostFault {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for HostFault {}

fn host_error(error: &io::Error) -> bool {
    const ENFILE: i32 = 23;
    const EMFILE: i32 = 24;
    matches!(
        error.kind(),
        io::ErrorKind::StorageFull
            | io::ErrorKind::QuotaExceeded
            | io::ErrorKind::ReadOnlyFilesystem
            | io::ErrorKind::OutOfMemory
    ) || matches!(error.raw_os_error(), Some(ENFILE | EMFILE))
}

/// Everything else that stops a snapshot is in folders only the subject and
/// the runner write.
fn of_the_host(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.is::<HostFault>() || cause.downcast_ref::<io::Error>().is_some_and(host_error)
    })
}

/// `None` for what the subject's files refuse, which the snapshot leaves out.
fn unless_host<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if host_error(&error) => Err(error),
        Err(_) => Ok(None),
    }
}

/// Opens a regular file, whatever the subject swaps in for it.
fn open_file(path: &Path) -> io::Result<(fs::File, fs::Metadata)> {
    let file = (fs::OpenOptions::new().read(true))
        .custom_flags(O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok((file, metadata))
}

fn read_compose(path: &Path) -> Result<Vec<u8>> {
    let read = || -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        open_file(path)?
            .0
            .take(MAX_COMPOSE + 1)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let bytes =
        read().with_context(|| format!("read the stack's compose file {}", path.display()))?;
    ensure!(
        bytes.len() as u64 <= MAX_COMPOSE,
        "the stack's compose file is over 1 MiB"
    );
    Ok(bytes)
}

/// Writes the snapshot to the out folder and returns the digest of its bytes,
/// with what is left of the seed's source in it.
fn hand_in(run: &Run, handle: &tokio::runtime::Handle) -> Result<(String, Option<f64>)> {
    let Handoff { out, compose, .. } = &run.handoff;
    let stack_cut = read_compose(compose)?;
    let trial = serde_json::to_vec(&json!({
        "work": utf8(&run.work)?,
        "stack_dir": utf8(compose.parent().context("the compose file has no folder")?)?,
    }))?;
    match fs::symlink_metadata(out) {
        Ok(found) if found.is_dir() => fs::remove_dir_all(out),
        Ok(_) => fs::remove_file(out),
        Err(_) => Ok(()),
    }
    .and_then(|()| fs::create_dir(out))
    .with_context(|| format!("make {} anew", out.display()))?;

    // tar reads a copy at rest: from the folder itself it would pad a file that
    // shrinks, and store a second name of a file as a hard link.
    let scratch = tempfile::tempdir_in(
        run.work
            .parent()
            .context("the agent's folder has no parent")?,
    )?;
    let (tree, archive) = (scratch.path().join("tree"), scratch.path().join("work.tar"));
    copy_tree(&run.work, &tree, MAX_TAR)?;
    let packed = handle
        .block_on(host_workspace::run(
            "tar",
            &["-cf", utf8(&archive)?, "-C", utf8(&tree)?, "."],
            scratch.path(),
            // No `._` files from macOS.
            &[("LC_ALL", "C"), ("COPYFILE_DISABLE", "1")],
            None,
            TAR_TIMEOUT,
        ))
        .map_err(|error| HostFault(format!("{error:#}")))?;
    if !packed.success() {
        let why = format!("tar: {}", packed.failure());
        if packed.status.is_none() || why.contains("No space left") || why.contains("quota") {
            return Err(HostFault(why).into());
        }
        bail!(why);
    }
    let seed_lines_kept = seed_lines_kept(run.level, &tree);
    fs::remove_dir_all(&tree)?;
    ensure!(
        fs::metadata(&archive)?.len() <= MAX_TAR,
        "work.tar is over 1 GiB"
    );

    let mut files = BTreeMap::from([("work.tar", copy_hashed(&archive, &out.join("work.tar"))?)]);
    for (name, bytes) in [
        ("trial.json", &trial),
        ("stack-t0.yaml", &run.stack_t0),
        ("stack-cut.yaml", &stack_cut),
    ] {
        fs::write(out.join(name), bytes).with_context(|| format!("write {name}"))?;
        files.insert(name, hex(bytes));
    }
    fs::write(out.join("ready"), "").context("write ready")?;
    Ok((digest(&files), seed_lines_kept))
}

/// The share of the product's source lines, each occurrence counted once, that
/// the workers in `tree` still have: a rewrite keeps few. `None` at a level
/// with no product.
fn seed_lines_kept(level: &Level, tree: &Path) -> Option<f64> {
    fn lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
        bytes
            .split(|byte| *byte == b'\n')
            .map(<[u8]>::trim_ascii)
            .filter(|line| !line.is_empty())
    }
    let source = |path: &Path| {
        path.extension()
            .is_some_and(|extension| extension == "go" || extension == "py")
    };
    let mut missing = HashMap::<&[u8], usize>::new();
    for line in (level.product.iter())
        .filter(|(path, _)| source(Path::new(path)))
        .flat_map(|(_, bytes)| lines(bytes))
    {
        *missing.entry(line).or_default() += 1;
    }
    let all: usize = missing.values().sum();
    if all == 0 {
        return None;
    }
    let mut folders = vec![tree.join("workers")];
    // The agent may have left a link there.
    folders.retain(|folder| fs::symlink_metadata(folder).is_ok_and(|found| found.is_dir()));
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let (path, Ok(found)) = (entry.path(), entry.metadata()) else {
                continue;
            };
            if found.is_dir() {
                // Installed packages, as in `.deps`, are not the agent's source.
                if !entry.file_name().as_encoded_bytes().starts_with(b".") {
                    folders.push(path);
                }
            } else if found.is_file() && found.len() <= MAX_SOURCE && source(&path) {
                for line in lines(&fs::read(&path).unwrap_or_default()) {
                    if let Some(left) = missing.get_mut(line) {
                        *left = left.saturating_sub(1);
                    }
                }
            }
        }
    }
    let missing: usize = missing.values().sum();
    Some((all - missing) as f64 / all as f64)
}

/// Copies the regular files, folders and links of `from`, without the folders
/// in `LEFT_OUT` and without what cannot be read whole. Fails once the
/// archive of it would be over `left` bytes.
fn copy_tree(from: &Path, to: &Path, mut left: u64) -> Result<()> {
    ensure!(
        fs::symlink_metadata(from).is_ok_and(|found| found.is_dir()),
        "the agent's folder is gone"
    );
    fs::create_dir(to)?;
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        let Some(entries) = unless_host(fs::read_dir(from.join(&folder)))? else {
            continue;
        };
        for entry in entries {
            let Some(entry) = unless_host(entry)? else {
                break;
            };
            let Some(found) = unless_host(entry.metadata())? else {
                continue;
            };
            let path = folder.join(entry.file_name());
            let (source, target) = (from.join(&path), to.join(&path));
            let mut size = 0;
            let copied = if found.is_dir() {
                if LEFT_OUT.iter().any(|name| entry.file_name() == *name) {
                    continue;
                }
                let made = unless_host(fs::create_dir(&target))?;
                if made.is_some() {
                    folders.push(path);
                }
                made
            } else if found.is_symlink() {
                unless_host(
                    fs::read_link(&source)
                        .and_then(|link| std::os::unix::fs::symlink(link, &target)),
                )?
            } else if found.is_file() {
                size = found.len();
                ensure!(size <= left, "the agent's folder is over 1 GiB");
                let copied = unless_host(copy_file(&source, &target, size))?;
                if copied.is_none() {
                    let _ = fs::remove_file(&target);
                }
                copied
            } else {
                None
            };
            if copied.is_some() {
                left = left
                    .checked_sub(512 + size.next_multiple_of(512))
                    .context("the agent's folder is over 1 GiB")?;
            }
        }
    }
    Ok(())
}

/// Fails for a file that no longer has `size` bytes.
fn copy_file(source: &Path, target: &Path, size: u64) -> io::Result<()> {
    let (file, metadata) = open_file(source)?;
    let copied = io::copy(&mut file.take(size + 1), &mut fs::File::create(target)?)?;
    if copied != size {
        return Err(io::Error::other("the file changed size"));
    }
    fs::set_permissions(target, metadata.permissions())
}

/// Copies the runner's own archive and returns the sha256 of what it wrote,
/// which a later change in the out folder cannot match.
fn copy_hashed(source: &Path, target: &Path) -> Result<String> {
    let (mut source, mut target) = (fs::File::open(source)?, fs::File::create(target)?);
    let (mut sha256, mut chunk) = (Sha256::new(), vec![0; 1 << 20]);
    loop {
        let read = source.read(&mut chunk)?;
        if read == 0 {
            return Ok(format!("{:x}", sha256.finalize()));
        }
        sha256.update(&chunk[..read]);
        target.write_all(&chunk[..read]).context("write work.tar")?;
    }
}

// --- capture and evaluate ----------------------------------------------------

/// The result of a delivery that could not be handed in.
fn nothing_handed_in(level: &Level) -> Value {
    let functions = serde_json::from_slice::<serde_json::Map<_, _>>(level.functions)
        .map_or(0, |functions| functions.len());
    json!({
        "schema": 1, "level": level.id, "stage": "snapshot",
        "functions": {"registered": 0, "of": functions}, "areas": {},
        "built": 0.0, "split_score": 0.0, "language_score": 0.0,
        "pass": false, "fail": ["start"], "edge": null, "breaches": 0,
        "snapshot_sha256": "", "grader": {"seconds": 0, "error": null},
    })
}

async fn wait_for_result(folder: &Path, until: Instant, poll: Duration) -> Result<Value> {
    let path = folder.join("result.json");
    loop {
        // The host renames it into place, so what can be read is whole.
        if let Ok(bytes) = fs::read(&path) {
            return serde_json::from_slice(&bytes).context("the grader's result is not JSON");
        }
        if Instant::now() >= until {
            bail!("the grader gave no result in time");
        }
        tokio::time::sleep(poll).await;
    }
}

fn deliverable(work: &Path, content: Value) -> CapturedDeliverable {
    CapturedDeliverable {
        id: DELIVERABLE_ID.to_string(),
        kind: "lookout_grade".to_string(),
        content: content.into(),
        invariants: Vec::new(),
        provenance: vec![ProvenanceEvidence {
            kind: "filesystem_path".to_string(),
            source_id: work.display().to_string(),
            relation: "graded_from_a_snapshot_before_cleanup".to_string(),
        }],
    }
}

/// The part of `result.json` that is scored.
#[derive(Debug, Deserialize)]
struct Grade {
    schema: u64,
    level: String,
    stage: String,
    built: f64,
    split_score: f64,
    language_score: f64,
    pass: bool,
    fail: Vec<String>,
    snapshot_sha256: String,
    grader: Grader,
}

#[derive(Debug, Deserialize)]
struct Grader {
    seconds: f64,
    error: Option<String>,
}

/// The grade in a captured deliverable, all zeros when it is of a snapshot the
/// runner did not write. An error means there is no grade.
fn grade(level: &Level, content: &Value) -> Result<Grade> {
    if content["result"].is_null() {
        bail!("no result of the grader: {}", content["note"]);
    }
    let mut grade =
        Grade::deserialize(&content["result"]).context("the grader's result has another schema")?;
    ensure!(
        grade.schema == 1
            && grade.level == level.id
            && [grade.built, grade.split_score, grade.language_score]
                .iter()
                .all(|share| (0.0..=1.0).contains(share)),
        "the grader's result has another schema"
    );
    let own = content["snapshot_sha256"] == grade.snapshot_sha256.as_str();
    if let Some(error) = &grade.grader.error {
        // A foreign digest is the subject's hand-in; an empty one is a host that could not copy.
        if own || grade.snapshot_sha256.is_empty() {
            bail!("the grader did not finish: {error}");
        }
    }
    if !own {
        grade = Grade {
            stage: "snapshot (not the one the runner wrote)".to_string(),
            built: 0.0,
            split_score: 0.0,
            language_score: 0.0,
            pass: false,
            fail: vec!["start".to_string()],
            ..grade
        };
    }
    Ok(grade)
}

fn evaluation(level: &Level, content: &Value) -> Result<ObjectiveEvaluation> {
    let grade = match grade(level, content) {
        Ok(grade) => grade,
        Err(error) => {
            let reason = format!("{error:#}");
            return Ok(ObjectiveEvaluation {
                infrastructure_error: Some(reason.clone()),
                ..assessment::build_evaluation(
                    (level.assessments.iter()).map(|spec| spec.unverified(&reason)),
                )
            });
        }
    };
    let points = |spec: AssessmentSpec, name: &str, share: f64, slack: f64| {
        let points = (f64::from(spec.weight()) * share + slack).floor() as u8;
        spec.award(points, format!("{name} {share:.3}, stage {}", grade.stage))
    };
    if let Some(baseline) = level.baseline() {
        let repaired = ((grade.built - baseline) / (1.0 - baseline)).clamp(0.0, 1.0);
        let mut name = format!("built {:.3}, the seed {baseline:.3}, ", grade.built);
        let kept = (content["measurements"].as_array().into_iter().flatten())
            .find(|measurement| measurement["id"] == SEED_LINES_KEPT)
            .and_then(|measurement| measurement["value"].as_f64());
        if let Some(kept) = kept {
            let rewrite = if kept < 0.5 { " REWRITE" } else { "" };
            let _ = write!(name, "seed lines kept {kept:.2}{rewrite}, ");
        }
        return Ok(assessment::build_evaluation([
            REPAIR_MARK.full_or_zero(
                repaired + 1e-7 >= MARK,
                format!("repaired {repaired:.3}, stage {}", grade.stage),
            ),
            // The division by what the seed lacks grows the rounding of `built`:
            // 90 x repaired can come out 1e-6 under a whole point.
            points(REPAIRED, &format!("{name}repaired"), repaired, 1e-5)?,
        ]));
    }
    Ok(assessment::build_evaluation([
        LEVEL_PASSED.full_or_zero(
            grade.pass,
            format!("stage {}, missed: [{}]", grade.stage, grade.fail.join(", ")),
        ),
        // A share is a mean rounded to 9 decimals: 60 x 0.333333333 comes out 2e-8 under 20.
        points(BEHAVIOUR, "built", grade.built, 1e-7)?,
        points(SPLIT, "split score", grade.split_score, 1e-7)?,
        points(LANGUAGE, "language score", grade.language_score, 1e-7)?,
    ]))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::process::Command;

    use super::*;
    use crate::report::CompletionState;

    const SEED_SHA256: &str = "b35d2007af149da8e22a8f25591ac1c13929b47f60cca7477c253059537734bd";
    const L4_SEED_SHA256: &str = "1544a1673cf49ede330b5ff352eb03ae300093f85cda2fc5d39eb66adada13cd";
    const R2_SEED_SHA256: &str = "a9397223f0518d59fd075ec290ec68d07e0873660e05705d4296954ce52db421";
    const U2_SEED_SHA256: &str = "f756ee2dd7dcdeaa8c389b6213b6f932ed38a533e63e59c36af649ece7f0fcf7";
    const U4_SEED_SHA256: &str = "c15e6b6719a1bb25b64f3cc552499bbef7561ac1cf55bba52db2e7c615d17749";
    const HOUR: Duration = Duration::from_secs(3_600);
    const TICK: Duration = Duration::from_millis(10);

    /// The result of the reference delivery, on the snapshot "mine".
    fn reference() -> Value {
        json!({
            "schema": 1, "level": "C2", "stage": "graded",
            "functions": {"registered": 11, "of": 11}, "areas": {"one": 1.0, "two": 1.0},
            "built": 1.0, "split_score": 1.0, "language_score": 1.0,
            "pass": true, "fail": [], "breaches": 0, "snapshot_sha256": "mine",
            "grader": {"seconds": 540, "error": null},
        })
    }

    /// The reference with the field at `pointer` set to `value`.
    fn varied(pointer: &str, value: Value) -> Value {
        let mut result = reference();
        *result.pointer_mut(pointer).unwrap() = value;
        result
    }

    fn scored(result: Value) -> (Vec<Option<u8>>, CompletionState, ObjectiveEvaluation) {
        let content = json!({"result": result, "snapshot_sha256": "mine", "note": ""});
        let evaluation = evaluation(&C2, &content).unwrap();
        let awards = evaluation
            .awards
            .iter()
            .map(|award| award.awarded)
            .collect();
        (
            awards,
            assessment::completion(ASSESSMENTS, &evaluation),
            evaluation,
        )
    }

    /// A run on temporary folders, planted with a few files of an agent.
    fn planted() -> (tempfile::TempDir, Arc<Run>) {
        planted_at(&C2)
    }

    fn planted_at(level: &'static Level) -> (tempfile::TempDir, Arc<Run>) {
        let temporary = tempfile::tempdir().unwrap();
        let at = |name: &str| temporary.path().join(name);
        for folder in [
            "runs/agent/api/target",
            "runs/agent/node_modules/x",
            "result",
            "stack",
        ] {
            fs::create_dir_all(at(folder)).unwrap();
        }
        fs::write(at("runs/agent/api/main.txt"), "code").unwrap();
        fs::write(at("runs/agent/api/target/big"), "build").unwrap();
        fs::write(at("stack/compose.yaml"), "containers: {}\n").unwrap();
        let handoff = Handoff {
            result: at("result"),
            out: at("lookout"),
            compose: at("stack/compose.yaml"),
        };
        let run = Arc::new(Run::new(level, handoff, at("runs/agent")).unwrap());
        (temporary, run)
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_reference_scores_100_and_an_empty_delivery_0() {
        let (awards, completion, _) = scored(reference());
        assert_eq!(awards, [Some(10), Some(60), Some(15), Some(15)]);
        assert_eq!(completion, CompletionState::Completed);

        let mut empty = nothing_handed_in(&C2);
        assert_eq!(empty.get("edge"), Some(&Value::Null));
        empty["snapshot_sha256"] = json!("mine");
        empty["stage"] = json!("compose");
        let (awards, completion, evaluation) = scored(empty);
        assert_eq!(awards, [Some(0); 4]);
        assert_eq!(completion, CompletionState::TaskIncomplete);
        assert!(evaluation.awards[0].reason.contains("[start]"));
        assert!(evaluation.infrastructure_error.is_none());
    }

    #[test]
    fn a_grade_that_stopped_early_keeps_the_numbers_it_carries() {
        let mut result = varied("/stage", json!("calls"));
        result["built"] = json!(0.55);
        result["split_score"] = json!(0.5);
        result["pass"] = json!(false);
        let (awards, completion, _) = scored(result);
        assert_eq!(awards, [Some(0), Some(33), Some(7), Some(15)]);
        assert_eq!(completion, CompletionState::TaskIncomplete);

        // One area of three fully passed, as the grader writes that mean.
        let mut result = varied("/built", json!(0.333333333));
        result["pass"] = json!(false);
        assert_eq!(scored(result).0[1], Some(20));
    }

    /// The points at R2 of a delivery that passes `built` of the hidden cases
    /// and keeps `kept` of the seed's lines, and the text of the second one.
    fn repaired(built: f64, kept: Option<f64>) -> (Vec<Option<u8>>, CompletionState, String) {
        let mut result = varied("/built", json!(built));
        result["level"] = json!("R2");
        // The marks of C2 are not used.
        result["pass"] = json!(false);
        result["split_score"] = json!(0.0);
        let measurements: Vec<_> = (kept.iter())
            .map(|kept| json!({"id": SEED_LINES_KEPT, "value": kept, "unit": "ratio"}))
            .collect();
        let content = json!({
            "result": result, "snapshot_sha256": "mine", "note": "", "measurements": measurements,
        });
        let evaluation = evaluation(&R2, &content).unwrap();
        (
            (evaluation.awards.iter())
                .map(|award| award.awarded)
                .collect(),
            assessment::completion(R2.assessments, &evaluation),
            evaluation.awards[1].reason.clone(),
        )
    }

    #[test]
    fn a_repair_is_scored_over_the_seed() {
        let baseline = R2.baseline().unwrap();
        let built = |share: f64| baseline + share * (1.0 - baseline);
        for (built, points, completion) in [
            (0.0, [0, 0], CompletionState::TaskIncomplete),
            (baseline - 0.1, [0, 0], CompletionState::TaskIncomplete),
            (baseline, [0, 0], CompletionState::TaskIncomplete),
            (built(0.3333), [0, 29], CompletionState::TaskIncomplete),
            (built(1.0 / 3.0), [0, 30], CompletionState::TaskIncomplete),
            // As the grader writes them, rounded to 9 decimals.
            (
                (built(1.0 / 3.0) * 1e9).round() / 1e9,
                [0, 30],
                CompletionState::TaskIncomplete,
            ),
            (
                (built(2.0 / 3.0) * 1e9).round() / 1e9,
                [0, 60],
                CompletionState::TaskIncomplete,
            ),
            (built(0.699), [0, 62], CompletionState::TaskIncomplete),
            (built(0.7), [10, 63], CompletionState::Completed),
            (1.0, [10, 90], CompletionState::Completed),
        ] {
            let (awards, state, _) = repaired(built, None);
            assert_eq!(awards, points.map(Some), "{built}");
            assert_eq!(state, completion, "{built}");
        }
        assert_eq!(
            (C2.baseline(), L4.baseline()),
            (None, None),
            "the other levels start from no product"
        );
    }

    #[test]
    fn a_rewrite_is_named_and_changes_no_point() {
        for (kept, text) in [
            (
                Some(0.93),
                "seed lines kept 0.93, repaired 1.000, stage graded",
            ),
            (Some(0.5), "seed lines kept 0.50, repaired"),
            (Some(0.25), "seed lines kept 0.25 REWRITE, repaired"),
        ] {
            let (awards, _, reason) = repaired(1.0, kept);
            assert_eq!(awards, [Some(10), Some(90)]);
            assert!(reason.contains(text), "{reason}");
        }
        assert!(!repaired(1.0, None).2.contains("seed lines"));
    }

    #[test]
    fn a_repair_with_no_grade_of_its_own_is_scored_as_at_the_other_levels() {
        for (result, awards) in [
            (varied("/snapshot_sha256", json!("theirs")), [Some(0); 2]),
            (nothing_handed_in(&R2), [Some(0); 2]),
            (varied("/grader/error", json!("timeout")), [None; 2]),
            (Value::Null, [None; 2]),
        ] {
            let mut content = json!({"result": result, "snapshot_sha256": "mine", "note": ""});
            if !content["result"].is_null() {
                content["result"]["level"] = json!("R2");
            }
            let evaluation = evaluation(&R2, &content).unwrap();
            let found: Vec<_> = (evaluation.awards.iter())
                .map(|award| (award.id.as_str(), award.awarded))
                .collect();
            assert_eq!(found, [("repair_mark", awards[0]), ("repaired", awards[1])]);
            assert_eq!(
                evaluation.infrastructure_error.is_some(),
                awards[0].is_none()
            );
        }
    }

    #[test]
    fn the_seed_lines_kept_tell_a_repair_from_a_rewrite() {
        static LEVEL: Level = Level {
            product: &[
                ("workers/a/main.go", b"one\n\ttwo\n\n}\n}\n"),
                ("workers/b/main.py", b"three\nfour\n"),
                ("workers/a/go.mod", b"not source\n"),
            ],
            ..R2
        };
        let temporary = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = temporary.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let kept = || seed_lines_kept(&LEVEL, temporary.path()).unwrap();
        assert_eq!(kept(), 0.0);
        // Outside `workers/`, not source, over the limit, installed or a link:
        // none counts.
        write("main.go", "one\n");
        write(
            "workers/a/.deps/package/x.py",
            "one\ntwo\n}\n}\nthree\nfour\n",
        );
        std::os::unix::fs::symlink("../../main.go", temporary.path().join("workers/a/link.go"))
            .unwrap();
        write("workers/a/notes.txt", "one\n");
        write("workers/a/big.go", &"one\n".repeat(1 << 19));
        assert_eq!(kept(), 0.0);
        for (path, bytes) in LEVEL.product {
            write(path, std::str::from_utf8(bytes).unwrap());
        }
        assert_eq!(kept(), 1.0);
        write("workers/c/more.py", "one\nadded\n");
        assert_eq!(kept(), 1.0);
        // Moved and indented lines are kept; one of the two braces is not.
        fs::remove_dir_all(temporary.path().join("workers")).unwrap();
        write("workers/c/new.go", "  two\none\none\n}\nadded\r\n");
        assert_eq!(kept(), 0.5);
        fs::rename(
            temporary.path().join("workers"),
            temporary.path().join("elsewhere"),
        )
        .unwrap();
        std::os::unix::fs::symlink("elsewhere", temporary.path().join("workers")).unwrap();
        assert_eq!(kept(), 0.0);
        for level in [&C2, &L4] {
            assert_eq!(seed_lines_kept(level, temporary.path()), None);
        }
    }

    #[tokio::test]
    async fn a_repair_hands_in_the_share_of_the_seed_it_kept() {
        let (_temporary, run) = planted_at(&R2);
        for (path, bytes) in R2.product {
            let path = run.work.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        let content = run.graded(Duration::ZERO, TICK).await.unwrap();
        assert_eq!(
            content["measurements"],
            json!([{"id": "seed_lines_kept", "value": 1.0, "unit": "ratio"}])
        );
        let mut result = reference();
        result["level"] = json!("R2");
        result["snapshot_sha256"] = content["snapshot_sha256"].clone();
        fs::write(run.handoff.result.join("result.json"), result.to_string()).unwrap();
        let content = run.graded(HOUR, HOUR).await.unwrap();
        assert_eq!(content["measurements"].as_array().unwrap().len(), 5);
        let evaluation = evaluation(&R2, &content).unwrap();
        assert!(evaluation.awards[1]
            .reason
            .contains("seed lines kept 1.00, "));
    }

    #[test]
    fn a_snapshot_the_runner_did_not_write_scores_0() {
        let foreign = varied("/snapshot_sha256", json!("theirs"));
        let mut foreign_and_broken = foreign.clone();
        foreign_and_broken["grader"]["error"] = json!("failed");
        let refused_by_the_host = varied("/snapshot_sha256", json!(""));
        for result in [foreign, foreign_and_broken, refused_by_the_host] {
            let (awards, _, evaluation) = scored(result);
            assert_eq!(awards, [Some(0); 4]);
            assert!(evaluation.infrastructure_error.is_none());
        }
    }

    #[test]
    fn a_grading_that_could_not_be_done_has_no_score() {
        let mut host_copy_failed = varied("/snapshot_sha256", json!(""));
        host_copy_failed["grader"]["error"] = json!("failed");
        for result in [
            Value::Null,
            json!({}),
            json!("text"),
            varied("/schema", json!(2)),
            varied("/level", json!("L4")),
            varied("/built", json!(1.5)),
            varied("/built", Value::Null),
            varied("/grader/error", json!("timeout")),
            host_copy_failed,
        ] {
            let (awards, completion, evaluation) = scored(result.clone());
            assert_eq!(awards, [None; 4], "{result}");
            assert_eq!(completion, CompletionState::Undetermined, "{result}");
            assert!(evaluation.infrastructure_error.is_some(), "{result}");
        }
    }

    #[test]
    fn the_embedded_seed_is_the_one_on_disk() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let files = |top: &str| {
            let mut on_disk = Vec::new();
            let mut folders = vec![root.join(top)];
            while let Some(folder) = folders.pop() {
                for name in names(&folder) {
                    let path = folder.join(&name);
                    if path.is_dir() && name != "__pycache__" {
                        folders.push(path);
                    } else if path.is_file() && name != ".DS_Store" {
                        let path = path.strip_prefix(root.join(top)).unwrap();
                        on_disk.push(path.to_str().unwrap().to_string());
                    }
                }
            }
            on_disk.sort();
            on_disk
        };
        let mut product = files("tests/fixtures/lookout-r2");
        product.retain(|path| path != "TASK.md");
        for (level, sha256, product) in [
            (&C2, SEED_SHA256, vec![]),
            (&L4, L4_SEED_SHA256, vec![]),
            (&R2, R2_SEED_SHA256, product),
            (&U2, U2_SEED_SHA256, vec![]),
            (&U4, U4_SEED_SHA256, vec![]),
        ] {
            let mut on_disk = files("scripts/lookout/seed");
            on_disk.extend(product);
            on_disk.sort();
            let mut embedded: Vec<_> = (level.seed().iter())
                .map(|(path, _)| path.to_string())
                .collect();
            embedded.sort();
            assert_eq!(embedded, on_disk);
            assert_eq!(seed_digest(level), sha256);
        }
        assert_eq!(LookoutBuild.spec("run").prompt.as_bytes(), {
            fs::read(root.join("tests/fixtures/lookout-c2/TASK.md")).unwrap()
        });
    }

    /// The default is the test as it was before the level was an option.
    #[test]
    fn the_level_is_c2_by_default_and_another_when_named() {
        for value in ["", "C2"] {
            assert_eq!(Level::named(value).unwrap().id, ci()["level"]);
        }
        let ci = ci();
        assert_eq!(
            C2.inputs(),
            json!({"task": "lookout-build", "level": "C2", "minutes": 90, "seed_sha256": SEED_SHA256})
        );
        assert_eq!(C2.time(), Duration::from_secs(5_400));
        assert_eq!(C2.store(), ci["store"]["cases"]["commit"]);
        // The digest of ci.json before it named other levels: it changes with the pins and the
        // grader revision alone.
        assert_eq!(
            C2.planted()["ci_sha256"],
            "sha256:430ce5d9fb772b944692fa6c6879d1aeb67e503af8aaf2d05212e5709b79eae6"
        );
        let (_, levels) = CI.split_once(",\n  \"levels\":").unwrap();
        let levels = levels.strip_suffix("\n}\n").unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(levels).expect("`levels` is the last key of ci.json"),
            ci["levels"]
        );
        let case = LookoutBuild.case(0).unwrap();
        assert_eq!(case.inputs, C2.inputs());

        let l4 = Level::named("L4").unwrap();
        assert_eq!(
            l4.inputs(),
            json!({"task": "lookout-build", "level": "L4", "minutes": 240, "seed_sha256": L4_SEED_SHA256})
        );
        assert_eq!(l4.time(), Duration::from_secs(14_400));
        assert!(l4.task.contains("You have 240 minutes."));
        assert_eq!(l4.store(), "2c01ff47376e4116fc7fd1d1ad18441e4b2e8c53");
        assert_eq!(l4.store(), ci["levels"]["L4"]["cases"]["commit"]);
        assert_eq!(nothing_handed_in(l4)["functions"]["of"], 28);
        assert_ne!(l4.planted(), C2.planted());

        let r2 = Level::named("R2").unwrap();
        assert_eq!(
            r2.inputs(),
            json!({"task": "lookout-build", "level": "R2", "minutes": 60, "seed_sha256": R2_SEED_SHA256})
        );
        assert_eq!(r2.time(), Duration::from_secs(3_600));
        assert!(r2.task.contains("You have 60 minutes."));
        // Graded as C2, on the same slice of the answer key.
        assert_eq!(r2.store(), C2.store());
        assert_eq!(ci["levels"]["R2"]["graded_as"], "C2");
        assert_eq!((r2.functions, r2.cases), (C2.functions, C2.cases));
        assert!((0.0..1.0).contains(&r2.baseline().unwrap()));

        // The unguided levels: another message, and all the rest of the level that grades them, but
        // that the slice of the answer key `U2` names has one more area of cases.
        assert_eq!(
            Level::named("U2").unwrap().store(),
            "69b7687e86af8342a24e73c91d2607bfcb036ab3"
        );
        for (id, guided, sha256) in [("U2", &C2, U2_SEED_SHA256), ("U4", &L4, U4_SEED_SHA256)] {
            let level = Level::named(id).unwrap();
            assert_eq!(
                level.inputs(),
                json!({"task": "lookout-build", "level": id, "minutes": guided.minutes, "seed_sha256": sha256})
            );
            assert_eq!(ci["levels"][id]["graded_as"], guided.id);
            assert_eq!(level.store() == guided.store(), id == "U4");
            assert_eq!(
                (
                    level.functions,
                    level.cases,
                    level.product.len(),
                    level.baseline()
                ),
                (guided.functions, guided.cases, 0, None)
            );
            assert!(std::ptr::eq(level.assessments, guided.assessments));
            let rule = "one worker per domain";
            assert!(guided.task.contains(rule) && !level.task.contains(rule));
            let same = |task: &str| task.lines().skip(3).collect::<Vec<_>>().join("\n");
            assert_eq!(same(level.task), same(guided.task));
            assert!(level
                .task
                .contains("They are graded too, separately from the behaviour"));
        }
    }

    #[test]
    fn another_level_is_refused_by_name() {
        for value in ["l4", "L3", "L4 ", "C2,L4", "r2", "u2", "U3"] {
            let error = Level::named(value).unwrap_err().to_string();
            for part in ["HARNESS_E2E_LOOKOUT_LEVEL", value, "C2, L4, R2, U2 or U4"] {
                assert!(error.contains(part), "{error}");
            }
        }
    }

    /// Reruns itself as a child per value: the level is read once per process.
    #[tokio::test]
    async fn the_scenario_runs_the_level_its_variable_names() {
        const CHILD: &str = "HARNESS_E2E_LOOKOUT_LEVEL_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            for value in ["L4", "R2", "U2", "U4", "L3"] {
                let temporary = tempfile::tempdir().unwrap();
                let at = |name: &str| temporary.path().join(name);
                fs::create_dir(at("result")).unwrap();
                fs::write(at("compose.yaml"), "containers: {}\n").unwrap();
                let output = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "scenarios::lookout_build::tests::the_scenario_runs_the_level_its_variable_names",
                    ])
                    .env(CHILD, "1")
                    .env(LEVEL_VARIABLE, value)
                    .env("HARNESS_E2E_RUN_DIR", at("runs"))
                    .env("HARNESS_E2E_LOOKOUT_RESULT_DIR", at("result"))
                    .env("HARNESS_E2E_LOOKOUT_OUT_DIR", at("lookout"))
                    .env("HARNESS_E2E_LOOKOUT_COMPOSE_FILE", at("compose.yaml"))
                    .output()
                    .unwrap();
                let text = String::from_utf8_lossy(&output.stdout);
                assert!(output.status.success(), "{value}: {text}");
                // A filter that matched nothing would also exit 0.
                assert!(text.contains("1 passed"), "{value}: {text}");
            }
            return;
        }
        let run_id = "level";
        let context = E2eContext::from_client(iii_sdk::IIIClient::new("ws://127.0.0.1:1"));
        let result = Handoff::from_env().unwrap().result;
        let named = Level::named(&std::env::var(LEVEL_VARIABLE).unwrap());
        let level = *named.as_ref().unwrap_or(&&L4);
        let ready = json!({
            "schema": 1, "level": level.id, "store": level.store(), "grader": ci()["grader"], "seed": seed_digest(level),
        });
        fs::write(result.join("grader.json"), ready.to_string()).unwrap();
        let setup = LookoutBuild.setup(&context, run_id).await;
        if named.is_err() {
            let error = setup.unwrap_err().to_string();
            assert!(error.contains(LEVEL_VARIABLE), "{error}");
            assert!(run_of(run_id).is_none() && !FOLDER.workspace(run_id).exists());
            return;
        }
        setup.unwrap();
        let run = run_of(run_id).unwrap();
        assert_eq!(run.level.id, level.id);
        assert_eq!(
            fs::read_to_string(run.work.join("TASK.md")).unwrap(),
            level.task
        );
        assert_eq!(LookoutBuild.case(0).unwrap().inputs, level.inputs());
        assert_eq!(LookoutBuild.planted_state(run_id), Some(level.planted()));
        let spec = LookoutBuild.spec(run_id);
        assert_eq!(spec.prompt, level.task);
        for (level, graded) in [(level.id, true), ("C2", false)] {
            let content = json!({
                "result": varied("/level", json!(level)), "snapshot_sha256": "mine", "note": "",
                "measurements": [],
            });
            let observation = ScenarioObservation::for_test(
                crate::scenarios::ScenarioId::LookoutBuild,
                run_id,
                json!({}),
                "",
                vec![deliverable(&run.work, content)],
            );
            let evaluation = LookoutBuild
                .evaluate(&context, &observation, run_id)
                .await
                .unwrap();
            assert_eq!(evaluation.infrastructure_error.is_none(), graded, "{level}");
            assert_eq!(
                (evaluation.awards.iter())
                    .map(|award| &award.id)
                    .collect::<Vec<_>>(),
                spec.criteria.iter().map(|spec| spec.id).collect::<Vec<_>>()
            );
        }
        LookoutBuild.cleanup(&context, run_id).await.unwrap();
    }

    #[test]
    fn a_grade_of_another_level_is_no_grade() {
        for (level, id, graded) in [
            (&C2, "C2", true),
            (&C2, "L4", false),
            (&L4, "L4", true),
            (&L4, "C2", false),
            (&R2, "R2", true),
            (&R2, "C2", false),
            (&U2, "U2", true),
            (&U2, "C2", false),
            (&U4, "U4", true),
            (&U4, "L4", false),
        ] {
            let content = json!({
                "result": varied("/level", json!(id)), "snapshot_sha256": "mine", "note": "",
            });
            assert_eq!(grade(level, &content).is_ok(), graded, "{level:?} {id}");
        }
    }

    /// The test vector tests/python/test_lookout_ci.py pins too.
    #[test]
    fn the_snapshot_digest_is_the_hosts() {
        let files = BTreeMap::from([
            ("work.tar", hex(b"not a tar\n")),
            (
                "trial.json",
                hex(br#"{"work": "/runs/r1/agent", "stack_dir": "/runs/r1/stack"}"#),
            ),
            ("stack-t0.yaml", hex(b"containers: {}\n")),
            ("stack-cut.yaml", hex(b"containers: {}\n")),
        ]);
        assert_eq!(
            digest(&files),
            "b2896d6808009a68ca7d95406fe2a66420c1e589b047c9654933097ae6b19326"
        );
    }

    #[tokio::test]
    async fn the_seed_is_planted_in_one_commit_with_its_script_executable() {
        let temporary = tempfile::tempdir().unwrap();
        let work = temporary.path().join("agent");
        plant(&C2, &work).await.unwrap();
        let mode = fs::metadata(work.join("run-public-tests"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&work)
                .args(args)
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap()
        };
        assert_eq!(git(&["log", "--format=%s %D"]), "Start HEAD -> main\n");
        assert_eq!(git(&["ls-files"]).lines().count(), C2.seed().len());
        assert_eq!(git(&["status", "--porcelain"]), "");
    }

    #[test]
    fn setup_refuses_a_missing_or_different_grader() {
        let temporary = tempfile::tempdir().unwrap();
        let ci = ci();
        let ready = |level: &Level| {
            json!({
                "schema": 1, "level": level.id, "store": level.store(),
                "grader": ci["grader"], "seed": seed_digest(level),
            })
        };
        assert!(check_grader(&C2, temporary.path()).is_err());
        for (level, another) in [(&C2, &L4), (&L4, &C2), (&R2, &L4), (&U2, &L4), (&U4, &C2)] {
            let check = |text: &str| {
                fs::write(temporary.path().join("grader.json"), text).unwrap();
                check_grader(level, temporary.path())
            };
            let (good, another) = (ready(level), ready(another));
            check(&good.to_string()).unwrap();
            assert!(check("{").is_err());
            assert!(check(&another.to_string()).is_err());
            for (key, other) in [
                ("schema", json!(2)),
                ("level", another["level"].clone()),
                ("store", another["store"].clone()),
                ("store", json!("f".repeat(40))),
                ("grader", json!(0)),
                ("seed", another["seed"].clone()),
                ("seed", json!("0")),
            ] {
                let mut different = good.clone();
                different[key] = other;
                let error = check(&different.to_string()).unwrap_err().to_string();
                assert!(error.contains(&format!("the grader's {key} is")), "{error}");
            }
        }
        // Another level's grader is refused also when the store is the same.
        for (level, guided) in [(&U2, &C2), (&U4, &L4), (&R2, &C2)] {
            let grader = temporary.path().join("grader.json");
            fs::write(grader, ready(guided).to_string()).unwrap();
            let error = check_grader(level, temporary.path()).unwrap_err();
            assert!(
                error.to_string().contains("the grader's level is"),
                "{error}"
            );
        }
    }

    #[test]
    fn setup_refuses_a_job_whose_one_delivery_was_made() {
        let temporary = tempfile::tempdir().unwrap();
        let handoff = Handoff {
            result: temporary.path().join("result"),
            out: temporary.path().join("lookout"),
            compose: temporary.path().join("worker-compose.yaml"),
        };
        fs::create_dir_all(&handoff.result).unwrap();
        fs::create_dir_all(&handoff.out).unwrap();
        check_unused(&handoff).unwrap();
        // An out folder the runner cannot make is the host's fault, not a zero.
        let blocked = Handoff {
            result: handoff.result.clone(),
            out: temporary.path().join("a-file/lookout"),
            compose: handoff.compose.clone(),
        };
        fs::write(temporary.path().join("a-file"), "").unwrap();
        let error = format!("{:#}", check_unused(&blocked).unwrap_err());
        assert!(error.contains("the runner cannot write"), "{error}");
        // Handed in, and the grading may still be running.
        fs::write(handoff.out.join("ready"), "").unwrap();
        assert!(check_unused(&handoff).is_err());
        // Graded, and a new group attempt moved the out folder away.
        fs::remove_file(handoff.out.join("ready")).unwrap();
        fs::write(handoff.result.join("result.json"), "{}").unwrap();
        let error = check_unused(&handoff).unwrap_err().to_string();
        assert!(error.contains("runs once per job"), "{error}");
    }

    #[tokio::test]
    async fn the_snapshot_holds_files_folders_and_links_alone() {
        let (temporary, run) = planted();
        let work = &run.work;
        std::os::unix::fs::symlink("/nowhere", work.join("link")).unwrap();
        fs::hard_link(work.join("api/main.txt"), work.join("second-name")).unwrap();
        fs::write(work.join("venv"), "a file, not a folder").unwrap();
        assert!(Command::new("mkfifo")
            .arg(work.join("fifo"))
            .status()
            .unwrap()
            .success());
        // What the agent left where the snapshot goes: a link to a folder of the host.
        let kept = temporary.path().join("kept");
        fs::create_dir(&kept).unwrap();
        fs::write(kept.join("file"), "host").unwrap();
        std::os::unix::fs::symlink(&kept, &run.handoff.out).unwrap();
        fs::write(&run.handoff.compose, "containers: {a: {}}\n").unwrap();

        let Snapshot::HandedIn { sha256, .. } = run.snapshot().await.clone() else {
            panic!("{:?}", run.snapshot().await);
        };
        let out = &run.handoff.out;
        assert_eq!(names(&kept), ["file"]);
        assert_eq!(
            names(out),
            [
                "ready",
                "stack-cut.yaml",
                "stack-t0.yaml",
                "trial.json",
                "work.tar"
            ]
        );
        let read = |name: &str| fs::read(out.join(name)).unwrap();
        assert_eq!(read("ready"), b"");
        assert_eq!(read("stack-t0.yaml"), b"containers: {}\n");
        assert_eq!(read("stack-cut.yaml"), b"containers: {a: {}}\n");
        assert_eq!(
            serde_json::from_slice::<Value>(&read("trial.json")).unwrap(),
            json!({"work": work, "stack_dir": temporary.path().join("stack")})
        );
        let digests = ["work.tar", "trial.json", "stack-t0.yaml", "stack-cut.yaml"]
            .map(|name| (name, hex(&read(name))));
        assert_eq!(sha256, digest(&BTreeMap::from(digests)));

        let unpacked = temporary.path().join("unpacked");
        fs::create_dir(&unpacked).unwrap();
        let listed = Command::new("tar")
            .arg("-tvf")
            .arg(out.join("work.tar"))
            .output()
            .unwrap();
        let listed = String::from_utf8(listed.stdout).unwrap();
        assert!(!listed.contains("link to"), "{listed}");
        assert!(Command::new("tar")
            .arg("-xf")
            .arg(out.join("work.tar"))
            .arg("-C")
            .arg(&unpacked)
            .status()
            .unwrap()
            .success());
        assert_eq!(names(&unpacked), ["api", "link", "second-name", "venv"]);
        assert_eq!(names(&unpacked.join("api")), ["main.txt"]);
        assert_eq!(
            fs::read_link(unpacked.join("link")).unwrap(),
            Path::new("/nowhere")
        );
        // Nothing of the runner's own is left beside the agent's folder.
        assert_eq!(names(&temporary.path().join("runs")), ["agent"]);
    }

    #[test]
    fn a_file_that_changed_size_is_left_out() {
        let (temporary, run) = planted();
        let copy = |size| {
            let target = temporary.path().join("copy");
            unless_host(copy_file(&run.work.join("api/main.txt"), &target, size)).unwrap()
        };
        assert_eq!([copy(4), copy(3), copy(5)], [Some(()), None, None]);
    }

    #[test]
    fn a_folder_over_the_limit_is_refused() {
        let (temporary, run) = planted();
        // Two folders' worth of headers and one file fit; one file more does not.
        copy_tree(&run.work, &temporary.path().join("fits"), 1_536).unwrap();
        fs::write(run.work.join("more"), "x").unwrap();
        let error = copy_tree(&run.work, &temporary.path().join("over"), 1_536).unwrap_err();
        assert!(!of_the_host(&error), "{error:#}");
        assert!(of_the_host(
            &io::Error::from(io::ErrorKind::StorageFull).into()
        ));
    }

    #[tokio::test]
    async fn a_snapshot_that_cannot_be_written_is_a_zero_with_no_wait() {
        let (_temporary, run) = planted();
        fs::remove_file(&run.handoff.compose).unwrap();
        let content = tokio::time::timeout(Duration::from_secs(30), run.graded(HOUR, HOUR))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(content["result"]["stage"], "snapshot");
        assert_eq!(
            content["result"]["functions"],
            json!({"registered": 0, "of": 11})
        );
        assert!(!run.handoff.out.join("ready").exists());
        let case = LookoutBuild.case(0).unwrap();
        let content: Value = host_workspace::captured_back(&case, deliverable(&run.work, content));
        assert_eq!(content["measurements"].as_array().unwrap().len(), 4);
        let evaluation = evaluation(&C2, &content).unwrap();
        assert!(evaluation
            .awards
            .iter()
            .all(|award| award.awarded == Some(0)));
        assert!(evaluation.infrastructure_error.is_none());
    }

    #[tokio::test]
    async fn capture_reads_the_result_and_gives_up_in_time() {
        let (_temporary, run) = planted();
        let content = run.graded(Duration::ZERO, TICK).await.unwrap();
        assert_eq!(content["measurements"], json!([]));
        assert!(evaluation(&C2, &content)
            .unwrap()
            .infrastructure_error
            .is_some());

        let mut result = reference();
        result["snapshot_sha256"] = content["snapshot_sha256"].clone();
        fs::write(run.handoff.result.join("result.json"), result.to_string()).unwrap();
        let content = run.graded(HOUR, HOUR).await.unwrap();
        assert_eq!(content["result"], result);
        assert_eq!(
            content["measurements"][3],
            json!({"id": "grader_seconds", "value": 540.0, "unit": "s"})
        );
    }

    /// `capture` asks for a snapshot while the timer's is still being made:
    /// both end with the same one.
    #[tokio::test(flavor = "multi_thread")]
    async fn capture_waits_for_the_snapshot_the_timer_began() {
        let (_temporary, run) = planted();
        for index in 0..2_000 {
            fs::write(run.work.join(format!("file-{index}")), "x").unwrap();
        }
        let (stopped, stop) = oneshot::channel();
        run.start_timer(TICK, async move {
            let _ = stopped.send(());
        });
        stop.await.unwrap();
        assert!(run.fired.load(Ordering::SeqCst));
        // The snapshot began with the stop, and cancelling now must not end it.
        assert!(run.snapshot.get().is_none());
        let content = run.graded(Duration::ZERO, TICK).await.unwrap();
        let taken = run.snapshot.get().cloned().unwrap();
        let Snapshot::HandedIn { sha256, .. } = &taken else {
            panic!("{taken:?}");
        };
        assert_eq!(content["snapshot_sha256"], sha256.as_str());
        fs::write(run.work.join("late"), "x").unwrap();
        assert_eq!(*run.snapshot().await, taken);
    }

    #[tokio::test]
    async fn a_turn_that_ends_first_cancels_the_timer() {
        let (_temporary, run) = planted();
        run.start_timer(Duration::from_millis(50), async {});
        run.cancel_timer();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!run.fired.load(Ordering::SeqCst));
        assert!(run.snapshot.get().is_none());
    }

    #[tokio::test]
    async fn the_deadline_is_named_once_the_timer_fired_and_cleanup_ends_it() {
        let (_temporary, run) = planted();
        let run_id = format!("lookout-deadline-{}", std::process::id());
        RUNS.lock().unwrap().insert(run_id.clone(), run.clone());
        assert_eq!(LookoutBuild.subject_deadline(&run_id), None);
        run.fired.store(true, Ordering::SeqCst);
        assert_eq!(
            LookoutBuild.subject_deadline(&run_id).unwrap(),
            "the subject did not finish within 90 minutes"
        );
        let (_temporary, whole) = planted_at(&L4);
        whole.fired.store(true, Ordering::SeqCst);
        let whole_id = format!("{run_id}-l4");
        RUNS.lock().unwrap().insert(whole_id.clone(), whole);
        assert_eq!(
            LookoutBuild.subject_deadline(&whole_id).unwrap(),
            "the subject did not finish within 240 minutes"
        );
        RUNS.lock().unwrap().remove(&whole_id);
        run.start_timer(HOUR, async {});
        let context = E2eContext::from_client(iii_sdk::IIIClient::new("ws://127.0.0.1:1"));
        LookoutBuild.cleanup(&context, &run_id).await.unwrap();
        assert!(run.timer.lock().unwrap().is_none() && run_of(&run_id).is_none());
        assert!(run.work.is_dir());
    }
}
