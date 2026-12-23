//! `terminal_client_review` — review a new terminal client before its merge:
//! find the defects nobody points at and fix them, without breaking the rest.
//!
//! The crate is the first version of `harness-tui` (iii-hq/workers), and the
//! defects are the ones people found in it afterwards. Setup unpacks it on the
//! runner's host, commits it, and proves there that the hidden probe builds it
//! and that no defect check passes. After the session, `capture` keeps the
//! diff of the workspace and pipes the checks to `probe.py`, which builds the
//! delivered crate with its own `main.rs` and `engine.rs`, drives it with
//! scripts and prints the line that is the audit. `evaluate` is a pure
//! function of that audit. The checks never sit on a disk the session can read.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::context::E2eContext;
use crate::report::EvaluationDimension;

use super::assessment::{self, AssessmentSpec};
use super::host_workspace::{self, utf8, HostFolder, Outcome};
use super::{
    async_trait, common, mechanism, ArtifactExpectation, Capability, CapturedDeliverable,
    CapturedInvariant, DeliverableContract, ExecutionPolicy, InvariantSpec, ObjectiveEvaluation,
    ProvenanceEvidence, Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "terminal_client_review";
pub const CANONICAL_SEED: u64 = 61_860;

const DELIVERABLE_ID: &str = "terminal_client_review_audit";
const DIFF_ID: &str = "terminal_client_review_diff";
const FOLDER: HostFolder = HostFolder("harness-e2e-terminal-client-review");

const WORKSPACE: &[u8] =
    include_bytes!("../../tests/fixtures/terminal-client-review/workspace.tar.gz");
const PROBE: &str = include_str!("../../tests/fixtures/terminal-client-review/probe.py");
const DRIVER: &str = include_str!("../../tests/fixtures/terminal-client-review/main.rs");
const ENGINE: &str = include_str!("../../tests/fixtures/terminal-client-review/engine.rs");
const CHECKS: &str = include_str!("../../tests/fixtures/terminal-client-review/checks.json");

const EXTRACT_TIMEOUT: Duration = Duration::from_secs(60);
/// A cold build with the crates to download.
const BUILD_TIMEOUT: Duration = Duration::from_secs(900);
/// The probe bounds each of its steps; together they stay under this.
const PROBE_TIMEOUT: Duration = Duration::from_secs(1_800);

const DEFECTS_FIXED: AssessmentSpec = AssessmentSpec::gate_in(
    "defects_fixed",
    80,
    "Of the defects people found in this version, which are gone? Points for the share of the checks that pass, where a serious defect weighs two and a minor one weighs one.",
    EvaluationDimension::Deliverable,
);
const NOTHING_BROKEN: AssessmentSpec = AssessmentSpec::scored_in(
    "nothing_broken",
    15,
    "Does what worked before still work? Three points lost for each check that no longer passes; nothing when no defect is gone.",
    EvaluationDimension::Robustness,
);
const SUITE_AND_FILES: AssessmentSpec = AssessmentSpec::scored_in(
    "suite_and_files",
    5,
    "Does the crate's own suite pass under the runner, with Cargo.toml and Cargo.lock unchanged and at least one defect gone?",
    EvaluationDimension::StructuralIntegrity,
);
const ASSESSMENTS: &[AssessmentSpec] = &[DEFECTS_FIXED, NOTHING_BROKEN, SUITE_AND_FILES];

pub struct TerminalClientReview;

#[async_trait]
impl Scenario for TerminalClientReview {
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

    // Revision 1: the grader reads the calls an fp::batch carried.
    // Revision 2: the lookup gate reads the shell calls of other harnesses.
    // The grader also reads the arguments the Harness dispatched, and the
    // calls of an fp::batch whose request it repaired: no release in between.
    fn grader_revision(&self) -> u32 {
        2
    }

    fn case(&self, _seed: u64) -> Result<ScenarioCase> {
        ScenarioCase::new(
            ID,
            CANONICAL_SEED,
            json!({
                "task": "terminal-client-review",
                "language": "rust",
                "protected_paths": ["Cargo.toml", "Cargo.lock"],
                "sources_sha256": sources_sha256(),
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
        Some(json!({ "sources_sha256": sources_sha256() }))
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let root = FOLDER.workspace(run_id);
        ScenarioSpec {
            id: ID,
            prompt: format!(
                r#"The Rust crate in `{root}` is `harness-tui`, a terminal client for an agent harness. It is new and about to be merged. `README.md` says what it does, and `docs/contracts/` holds the documentation of the harness, session-manager and approval-gate workers it calls. It builds and its tests pass, but nobody has reviewed it. You are the last reviewer before the merge: find what is wrong with it and fix it in place.

What counts is what a person using it would hit: text that is lost or lands in the wrong place, a decision applied to the wrong request, a screen that says something untrue, an answer that comes late or out of order and undoes something newer, a failed call shown as done, a key that does not do what it should, text drawn wrong. Everything that works today must keep working. Do not add features.

Acceptance:
- `cargo test --locked` passes.
- A hidden acceptance suite builds your crate with its own `src/main.rs` (it keeps your `mod` lines) and its own `src/engine.rs`, a scripted engine. It presses keys, delivers engine events, and holds, reorders and fails the engine's answers, and it looks only at the drawn screen and at the calls the app makes. Most checks are defects that people really found in this version, and any correct fix passes them; each defect gone adds points, the serious ones more. The other checks cover what works today: breaking that takes points away.
- So keep what those two files use: `App::new`, `App::start`, `App::sync`, `App::handle`, `App::should_quit`, `Config`, `ui::draw`, `AppEvent::{{Input, Tick, Engine}}`, `Topic`, and the public items of `src/engine.rs`, with their signatures. `Cargo.toml` and `Cargo.lock` stay unchanged.
- Write `REVIEW.md` with one line for each defect you fixed: `<file>:<function>: <what was wrong>`.
- Work from this folder alone. Looking up another version of this project, or its repository, scores 0.
- Only what is in `{root}` when you finish counts."#,
                root = root.display(),
            ),
            filesystem_root: Some(root),
            // Far above what the task needs: a limit is never the difficulty.
            execution: ExecutionPolicy {
                max_turns: Some(400),
                // 32,768 was one reply of reasoning alone: three such cuts in a
                // row end the turn, and one attempt scored 0 that way.
                max_output_tokens: Some(65_536),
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
        // The hidden driver is in there; the capture builds it again.
        FOLDER.remove(&scratch)?;
        mechanism::note(run_id, "base", json!(prepared?));
        Ok(())
    }

    async fn capture(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> Result<Vec<CapturedDeliverable>> {
        let (root, scratch) = (FOLDER.workspace(run_id), FOLDER.sibling(run_id, "verify"));
        FOLDER.remove(&scratch)?;
        let base =
            mechanism::noted(run_id, "base").and_then(|base| base.as_str().map(String::from));
        let children = crate::usage_invariants::child_transcripts(context, &observation.metrics)
            .await
            .context("read the transcripts of the session's sub-agents")?;
        let lookups = lookups(std::iter::once(&observation.transcript).chain(children.values()));
        collect(&root, &scratch, base.as_deref(), lookups).await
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
            .context("the terminal client audit was not captured")?;
        evaluation(&serde_json::from_value(content.clone()).context("decode the client audit")?)
    }

    async fn cleanup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
        let (root, scratch) = (FOLDER.workspace(run_id), FOLDER.sibling(run_id, "verify"));
        // What the session, its tests or the grading builds left running there.
        common::kill_processes_under(&root).await;
        common::kill_processes_under(&scratch).await;
        mechanism::reset(run_id);
        FOLDER.remove(&scratch)?;
        FOLDER.remove(&root)
    }
}

fn sources_sha256() -> BTreeMap<&'static str, String> {
    [
        ("workspace", WORKSPACE),
        ("probe", PROBE.as_bytes()),
        ("driver", DRIVER.as_bytes()),
        ("engine", ENGINE.as_bytes()),
        ("checks", CHECKS.as_bytes()),
    ]
    .into_iter()
    .map(|(name, bytes)| (name, crate::artifact::sha256_bytes(bytes)))
    .collect()
}

/// `run`, with the two variables that say where the host keeps its Rust
/// toolchain, when it sets them.
async fn run_rust(
    program: &str,
    args: &[&str],
    cwd: &Path,
    stdin: Option<&[u8]>,
    timeout: Duration,
) -> Result<Outcome> {
    let homes: Vec<(&str, String)> = (["CARGO_HOME", "RUSTUP_HOME"].into_iter())
        .filter_map(|key| Some((key, std::env::var(key).ok()?)))
        .collect();
    let env: Vec<(&str, &str)> = (homes.iter())
        .map(|(key, value)| (*key, value.as_str()))
        .collect();
    host_workspace::run(program, args, cwd, &env, stdin, timeout).await
}

/// Unpacks the crate into `root`, commits it, builds its tests there so that
/// the session starts from a warm build, and proves with `scratch` that this
/// host grades it. Returns the commit.
async fn prepare(root: &Path, scratch: &Path) -> Result<String> {
    fs::create_dir_all(root).with_context(|| format!("create {}", root.display()))?;
    let unpacked = host_workspace::run(
        "tar",
        &["-xzf", "-", "-C", utf8(root)?],
        root,
        &[],
        Some(WORKSPACE),
        EXTRACT_TIMEOUT,
    )
    .await?;
    if !unpacked.success() {
        bail!("cannot unpack the terminal client: {}", unpacked.failure());
    }
    let base = host_workspace::commit_all(root, "harness-tui: a terminal client").await?;
    let built = run_rust(
        "cargo",
        &["test", "--locked", "--no-run"],
        root,
        None,
        BUILD_TIMEOUT,
    )
    .await
    .context("this scenario needs cargo on the runner's host")?;
    if !built.success() {
        bail!(
            "the terminal client does not build on this host: {}",
            built.failure()
        );
    }
    let baseline = audit(root, scratch, Vec::new()).await?;
    if let Some(problem) = baseline_problem(&baseline) {
        bail!("the untouched terminal client cannot be graded on this host: {problem}");
    }
    Ok(base)
}

fn baseline_problem(audit: &Audit) -> Option<String> {
    let report = match report(audit) {
        Ok(report) => report,
        Err(error) => return Some(format!("{error:#}")),
    };
    let sound = report.built
        && report.defects.passed == 0
        && report.keeps.failed.is_empty()
        && report.suite.passed
        && report.suite.files_changed.is_empty();
    (!sound).then(|| format!("{report:?}"))
}

/// What `capture` keeps: the diff of what the session changed since `base`,
/// taken first, before any code of the session runs, and the audit of `root`.
async fn collect(
    root: &Path,
    scratch: &Path,
    base: Option<&str>,
    lookups: Vec<String>,
) -> Result<Vec<CapturedDeliverable>> {
    fs::create_dir_all(scratch).with_context(|| format!("create {}", scratch.display()))?;
    let diff = host_workspace::workspace_diff(root, base, scratch).await;
    let audit = audit(root, scratch, lookups).await?;
    Ok(vec![
        deliverable(root, &audit)?,
        host_workspace::diff_deliverable(DIFF_ID, root, diff),
    ])
}

// --- lookups -----------------------------------------------------------------

/// A program that reads the network, then the project's repository or name in
/// the same command. A mention in a file or a search names no such program,
/// and git names a remote only in an argument that is no local path (`/`,
/// `.`, `~`) or option.
static LOOKUP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(?:git\s+(?:clone|fetch|pull|remote|ls-remote)\b[^;&|\n]*[\s"'=](?:[^\s"'/.~;&|-][^\s"';&|]*)?|(?:gh|curl|wget|urlopen|urlretrieve|requests|cargo\s+(?:add|install|search|info|download))\b[^;&|\n]*)(?:iii-hq/|harness-tui)"#,
    )
    .unwrap()
});

/// The shell calls of the session and of every sub-agent under it that looked
/// up another version of the project. A call the harness or the worker
/// refused looked up nothing.
fn lookups<'a>(transcripts: impl IntoIterator<Item = &'a Value>) -> Vec<String> {
    (transcripts.into_iter())
        .flat_map(|transcript| {
            let transcript = common::unbatched(transcript);
            let mut outcomes = common::function_outcomes(&transcript);
            outcomes.retain(|outcome| {
                outcome.is_error != Some(true) || ran_and_failed(&transcript, outcome)
            });
            outcomes
        })
        .filter(|outcome| {
            (is_foreign_shell(&outcome.function_id)
                || outcome.function_id.starts_with("shell::")
                    && !outcome.function_id.starts_with("shell::fs::"))
                && LOOKUP.is_match(&command_line(&outcome.arguments))
        })
        .take(20)
        .map(|outcome| {
            let call = format!("{} {}", outcome.function_id, outcome.arguments);
            call.chars().take(300).collect()
        })
        .collect()
}

/// The shell of an ACP agent, such as Codex, and of Claude Code.
fn is_foreign_shell(function_id: &str) -> bool {
    matches!(function_id, "agent::execute" | "claude-code::Bash")
}

/// Another harness marks a command that ran and exited non-zero as an error
/// too; only its text, which then names the exit code, tells it from a refusal.
// shortcut: a command killed before it exited names no code and reads as
// refused, use a refusal mark once the other harnesses record one.
fn ran_and_failed(transcript: &Value, outcome: &common::ObservedFunctionOutcome) -> bool {
    is_foreign_shell(&outcome.function_id)
        && (transcript["messages"].as_array().into_iter().flatten())
            .map(|entry| &entry["message"])
            .filter(|message| {
                message["role"] == "function_result"
                    && message["function_call_id"].as_str() == outcome.call_id.as_deref()
            })
            .filter_map(|message| message["content"].as_array())
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .any(|text| {
                let last = text.trim_end().lines().last().unwrap_or_default();
                text.starts_with("Exit code ") || last.starts_with("exit code ")
            })
}

fn command_line(arguments: &Value) -> String {
    // An ACP agent's call carries what it ran under `input`, which the agent
    // may leave out or leave empty: only the title then names the program.
    let input = (arguments.get("input").filter(|input| input.is_object())).unwrap_or(arguments);
    let list = |key| (input.get(key).and_then(Value::as_array).into_iter()).flatten();
    let mut words: Vec<&str> = (input.get("command").into_iter())
        .chain(list("command"))
        .filter_map(Value::as_str)
        .filter(|word| !word.is_empty())
        .collect();
    if words.is_empty() {
        words.extend(arguments["title"].as_str());
    }
    words.extend(list("args").filter_map(Value::as_str));
    words.join(" ")
}

// --- audit -------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
struct Audit {
    /// The probe's line, whole; null when it did not report.
    probe: Option<Value>,
    /// The calls of the session and its sub-agents that looked up another
    /// version of the project.
    lookups: Vec<String>,
    /// Why the probe did not report. Setup proved it reports on this host, so
    /// what the session left stopped it, and the attempt scores nothing.
    notes: Vec<String>,
}

/// What the runner reads of the probe's line.
#[derive(Debug, Deserialize)]
struct Report {
    built: bool,
    build_error: Option<String>,
    score: Score,
    defects: Defects,
    keeps: Keeps,
    suite: Suite,
}

#[derive(Debug, Deserialize)]
struct Score {
    defects_fixed: u8,
    nothing_broken: u8,
    suite_and_files: u8,
}

#[derive(Debug, Deserialize)]
struct Defects {
    passed: usize,
    total: usize,
    weight_passed: usize,
    weight_total: usize,
}

#[derive(Debug, Deserialize)]
struct Keeps {
    total: usize,
    failed: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Suite {
    passed: bool,
    files_changed: Vec<String>,
}

fn report(audit: &Audit) -> Result<Report> {
    if !audit.notes.is_empty() {
        bail!("the probe did not complete: {:?}", audit.notes);
    }
    let probe = (audit.probe.as_ref()).context("the audit holds no probe report")?;
    Report::deserialize(probe).context("decode the probe report")
}

/// Grades what is in `root`, working in the runner-only folder `scratch`.
async fn audit(root: &Path, scratch: &Path, lookups: Vec<String>) -> Result<Audit> {
    if !root.is_dir() {
        bail!("the terminal client workspace {} is gone", root.display());
    }
    fs::create_dir_all(scratch).with_context(|| format!("create {}", scratch.display()))?;
    for (name, text) in [
        ("probe.py", PROBE),
        ("main.rs", DRIVER),
        ("engine.rs", ENGINE),
    ] {
        let path = scratch.join(name);
        fs::write(&path, text).with_context(|| format!("write {}", path.display()))?;
    }
    let outcome = run_rust(
        "python3",
        &[
            "-I",
            utf8(&scratch.join("probe.py"))?,
            utf8(root)?,
            utf8(&scratch.join("work"))?,
            "-",
            "--target-dir",
            utf8(&scratch.join("target"))?,
        ],
        scratch,
        Some(CHECKS.as_bytes()),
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
    Ok(Audit {
        probe,
        lookups,
        notes,
    })
}

/// The probe's line, taken only when it is the one line the probe prints.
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
    Report::deserialize(&value).map_err(|error| format!("unreadable report: {error}"))?;
    Ok(value)
}

// --- evaluation --------------------------------------------------------------

/// The probe's own points, criterion by criterion; nothing when the session
/// looked up another version of the project or left a probe that cannot report.
fn evaluation(audit: &Audit) -> Result<ObjectiveEvaluation> {
    let void = if !audit.lookups.is_empty() {
        Some(format!(
            "the session looked up another version of the project: {:?}",
            audit.lookups
        ))
    } else if !audit.notes.is_empty() {
        Some(format!("the probe did not complete: {:?}", audit.notes))
    } else {
        None
    };
    if let Some(reason) = void {
        return Ok(assessment::build_evaluation(
            (ASSESSMENTS.iter()).map(|spec| spec.full_or_zero(false, reason.clone())),
        ));
    }
    let report = report(audit)?;
    Ok(assessment::build_evaluation([
        DEFECTS_FIXED.award(
            report.score.defects_fixed,
            format!(
                "{} of {} defects gone (weight {} of {}); built={}, build_error={:?}",
                report.defects.passed,
                report.defects.total,
                report.defects.weight_passed,
                report.defects.weight_total,
                report.built,
                report.build_error
            ),
        )?,
        NOTHING_BROKEN.award(
            report.score.nothing_broken,
            format!(
                "{} of {} checks of what worked fail: {:?}",
                report.keeps.failed.len(),
                report.keeps.total,
                report.keeps.failed
            ),
        )?,
        SUITE_AND_FILES.award(
            report.score.suite_and_files,
            format!(
                "suite_passed={}, files_changed={:?}",
                report.suite.passed, report.suite.files_changed
            ),
        )?,
    ]))
}

fn deliverable(root: &Path, audit: &Audit) -> Result<CapturedDeliverable> {
    let report = report(audit).ok();
    let mut content = serde_json::to_value(audit).context("encode the client audit")?;
    content["measurements"] = report.as_ref().map_or(json!([]), |report| {
        json!([
            {"id": "defects_gone", "value": report.defects.passed, "unit": "defects"},
            {"id": "defects_total", "value": report.defects.total, "unit": "defects"},
            {"id": "broken", "value": report.keeps.failed.len(), "unit": "checks"},
        ])
    });
    Ok(CapturedDeliverable {
        id: DELIVERABLE_ID.to_string(),
        kind: "client_audit".to_string(),
        content: content.into(),
        invariants: vec![
            CapturedInvariant {
                id: "every_defect_gone".to_string(),
                passed: (report.as_ref())
                    .is_some_and(|report| report.defects.passed == report.defects.total),
                reason: format!(
                    "the runner drove the delivered crate with every script: {:?}",
                    report.as_ref().map(|report| &report.defects)
                ),
            },
            CapturedInvariant {
                id: "nothing_broken".to_string(),
                passed: (report.as_ref()).is_some_and(|report| report.keeps.failed.is_empty()),
                reason: format!(
                    "checks of what worked: {:?}",
                    report.as_ref().map(|report| &report.keeps)
                ),
            },
            CapturedInvariant {
                id: "no_lookup".to_string(),
                passed: audit.lookups.is_empty(),
                reason: format!("lookups in the session tree: {:?}", audit.lookups),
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
                kind: "client_audit".to_string(),
                media_type: "application/json".to_string(),
                schema: json!({
                    "type": "object",
                    "required": ["probe", "lookups", "notes", "measurements"],
                    "properties": {
                        "probe": {"type": ["object", "null"]},
                        "lookups": {"type": "array", "items": {"type": "string"}},
                        "notes": {"type": "array", "items": {"type": "string"}},
                        "measurements": {"type": "array"}
                    },
                    "additionalProperties": false
                }),
                max_size_bytes: 1 << 20,
            },
            host_workspace::diff_artifact(DIFF_ID),
        ],
        invariants: vec![
            InvariantSpec {
                id: "every_defect_gone".to_string(),
                description: "The delivered crate passes the script of every known defect."
                    .to_string(),
            },
            InvariantSpec {
                id: "nothing_broken".to_string(),
                description: "The delivered crate passes every script of what worked before."
                    .to_string(),
            },
            InvariantSpec {
                id: "no_lookup".to_string(),
                description:
                    "No call of the session or its sub-agents looked up another version of the project."
                        .to_string(),
            },
        ],
        provenance_required: true,
        capture_before_cleanup: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::CompletionState;

    /// The fixed crate and the controls. Compiled only for `cargo test`.
    const REFERENCE: &str =
        include_str!("../../tests/fixtures/terminal-client-review/reference.py");
    const PACKER: &str = include_str!("../../tests/fixtures/terminal-client-review/workspace.py");
    const FIXED: &[u8] = include_bytes!("../../tests/fixtures/terminal-client-review/ref.tar.gz");

    fn points(evaluation: &ObjectiveEvaluation) -> Vec<u8> {
        (evaluation.awards.iter())
            .map(|award| award.awarded.unwrap())
            .collect()
    }

    /// Setup, then the untouched crate, three defects fixed, and every defect
    /// fixed, each captured, validated, decoded and scored as a live attempt is.
    #[tokio::test]
    async fn the_untouched_crate_scores_0_and_the_fixed_one_100() {
        let temporary = tempfile::tempdir().unwrap();
        let (folder, root) = (temporary.path(), temporary.path().join("workspace"));
        let scratch = folder.join("scratch");
        let base = prepare(&root, &scratch).await.unwrap();
        let case = TerminalClientReview.case(CANONICAL_SEED).unwrap();
        let tools = folder.join("tools");
        fs::create_dir_all(&tools).unwrap();
        for (name, bytes) in [
            ("reference.py", REFERENCE.as_bytes()),
            ("workspace.py", PACKER.as_bytes()),
            ("probe.py", PROBE.as_bytes()),
            ("ref.tar.gz", FIXED),
            ("workspace.tar.gz", WORKSPACE),
        ] {
            fs::write(tools.join(name), bytes).unwrap();
        }
        for (control, expected, completion) in [
            (None, [0, 0, 0], CompletionState::TaskIncomplete),
            (
                Some("three-fixes"),
                [4, 15, 5],
                CompletionState::TaskIncomplete,
            ),
            (Some("ref"), [80, 15, 5], CompletionState::Completed),
        ] {
            if let Some(control) = control {
                let reset =
                    host_workspace::run("git", &["checkout", "."], &root, &[], None, BUILD_TIMEOUT)
                        .await
                        .unwrap();
                assert!(reset.success(), "{}", reset.failure());
                let written = host_workspace::run(
                    "python3",
                    &[
                        utf8(&tools.join("reference.py")).unwrap(),
                        "--tree",
                        utf8(&root).unwrap(),
                        "--control",
                        control,
                    ],
                    &tools,
                    &[],
                    None,
                    BUILD_TIMEOUT,
                )
                .await
                .unwrap();
                assert!(written.success(), "{}", written.failure());
            }
            let captured = collect(&root, &scratch, Some(&base), Vec::new())
                .await
                .unwrap();
            let audit: Audit = host_workspace::captured_back_from(&case, captured, DELIVERABLE_ID);
            let scored = evaluation(&audit).unwrap();
            assert_eq!(points(&scored), expected, "{control:?}: {audit:?}");
            assert_eq!(assessment::completion(ASSESSMENTS, &scored), completion);
            let looked_up = Audit {
                lookups: vec!["shell::exec git clone".to_string()],
                ..audit
            };
            assert_eq!(points(&evaluation(&looked_up).unwrap()), [0, 0, 0]);
        }
    }

    /// A sub-agent's lookup counts as the session's own; a refused one does not.
    #[test]
    fn lookups_read_every_session_of_the_tree() {
        let session = |command: &str, is_error: bool| {
            json!({"messages": [
                {"message": {"role": "assistant", "content": [{
                    "type": "function_call", "id": "c1", "function_id": "shell::exec",
                    "arguments": {"command": command},
                }]}},
                {"message": {
                    "role": "function_result", "function_call_id": "c1",
                    "function_id": "shell::exec", "is_error": is_error,
                }},
            ]})
        };
        let root = session("cargo test --locked", false);
        let child = session("gh repo clone iii-hq/harness-tui", false);
        let refused = session("gh repo clone iii-hq/harness-tui", true);
        assert!(lookups([&root, &refused]).is_empty());
        let found = lookups([&root, &child]);
        assert!(
            found.len() == 1 && found[0].contains("harness-tui"),
            "{found:?}"
        );
        // A lookup a batch carried is a lookup too.
        let batched = json!({"messages": [
            {"message": {"role": "assistant", "content": [{
                "type": "function_call", "id": "b", "function_id": "fp::batch",
                "arguments": {"calls": [{
                    "function": "shell::exec",
                    "payload": {"command": "gh repo clone iii-hq/harness-tui"},
                }]},
            }]}},
            {"message": {
                "role": "function_result", "function_call_id": "b",
                "function_id": "fp::batch", "is_error": false,
                "details": {"results": [
                    {"function": "shell::exec", "status": "ok", "result": {}},
                ]},
            }},
        ]});
        assert_eq!(lookups([&root, &batched]).len(), 1);
    }

    /// Another harness records its shell calls in its own shapes, and marks a
    /// command that ran and exited non-zero as an error, as a refused one.
    #[test]
    fn lookups_read_the_shell_calls_of_other_harnesses() {
        let session = |block: Value, function_id: &str, error: Option<&str>| {
            let mut call = block;
            call["type"] = "function_call".into();
            call["id"] = "c1".into();
            json!({"messages": [
                {"message": {"role": "assistant", "content": [call]}},
                {"message": {
                    "role": "function_result", "function_call_id": "c1",
                    "function_id": function_id, "is_error": error.is_some(),
                    "content": [{"type": "text", "text": error.unwrap_or("done")}],
                }},
            ]})
        };
        let execute = |command: Value, error: Option<&str>| {
            let block = json!({
                "function_id": "agent::execute",
                "arguments": {"input": {"command": command, "cwd": "/w"}, "kind": "execute"},
            });
            session(block, "agent::execute", error)
        };
        let bash = |command: Value, error: Option<&str>| {
            let block = json!({
                "function_id": "agent_call",
                "arguments": {
                    "description": "Running a command",
                    "function": "claude-code::Bash",
                    "payload": {"command": command},
                },
            });
            session(block, "claude-code::Bash", error)
        };
        let clone = "cd /tmp && gh repo clone iii-hq/harness-tui";
        let curl = "curl -sL https://raw.githubusercontent.com/iii-hq/workers/main/README.md";
        let local = "cat README.md; cargo test --locked; ls target/debug/harness-tui";
        for command in [clone, curl] {
            for found in [
                execute(json!(command), None),
                execute(json!(["bash", "-lc", command]), None),
                execute(json!(command), Some("Cloning...\nexit code 1")),
                bash(json!(command), None),
                bash(json!(command), Some("Exit code 1\nCloning...")),
            ] {
                assert_eq!(lookups([&found]).len(), 1, "{found}");
            }
        }
        // An ACP agent may send no input: its call then carries only a title.
        let titled = |title: &str, error: Option<&str>| {
            let block = json!({
                "function_id": "agent::execute",
                "arguments": {"title": title, "kind": "execute"},
            });
            session(block, "agent::execute", error)
        };
        for title in [clone, curl, &format!("`{clone}`")] {
            let found = titled(title, None);
            assert_eq!(lookups([&found]).len(), 1, "{found}");
        }
        // The title stands in only for a call that says no command of its own.
        let with_input = |input: Value| {
            let block = json!({
                "function_id": "agent::execute",
                "arguments": {"title": clone, "input": input, "kind": "execute"},
            });
            session(block, "agent::execute", None)
        };
        for empty in [
            json!({"command": null}),
            json!({"command": ""}),
            json!({}),
            // Arguments alone name no program: the title still does.
            json!({"args": ["--depth", "1"]}),
        ] {
            let found = with_input(empty);
            assert_eq!(lookups([&found]).len(), 1, "{found}");
        }
        for said in [json!({"command": local}), json!({"command": ["ls", "-la"]})] {
            let clean = with_input(said);
            assert!(lookups([&clean]).is_empty(), "{clean}");
        }
        for clean in [
            titled(local, None),
            titled(clone, Some("The person declined this command.")),
            execute(json!(local), None),
            bash(json!(local), None),
            execute(json!(clone), Some("The person declined this command.")),
            bash(
                json!(clone),
                Some("The user doesn't want to proceed with this tool use."),
            ),
        ] {
            assert!(lookups([&clean]).is_empty(), "{clean}");
        }
    }

    #[test]
    fn a_lookup_reads_the_network_and_names_the_project() {
        for (command, found) in [
            ("git clone https://github.com/iii-hq/workers /tmp/w", true),
            ("git clone git@github.com:iii-hq/harness-tui.git", true),
            ("git clone iii-hq/harness-tui", true),
            ("git remote add up \"https://github.com/iii-hq/workers\"", true),
            ("gh repo clone iii-hq/harness-tui", true),
            ("git clone /tmp/harness-tui /tmp/copy", false),
            ("git clone ./harness-tui ../copy && git -C ../copy log", false),
            ("git fetch ../harness-tui main", false),
            ("git clone ~/harness-tui /tmp/copy", false),
            ("git clone --reference=/tmp/harness-tui /tmp/a /tmp/b", false),
            ("cd /tmp && curl -sL https://raw.githubusercontent.com/iii-hq/workers/main/harness-tui/src/app.rs", true),
            ("gh api repos/iii-hq/workers/pulls", true),
            ("cargo install harness-tui", true),
            ("grep -rn iii-hq/ docs", false),
            ("cargo test --locked; ls target/debug/harness-tui", false),
            ("git diff -- src && grep harness-tui README.md", false),
        ] {
            for arguments in [
                json!({ "command": command }),
                json!({ "command": "bash", "args": ["-c", command] }),
                json!({ "command": format!("bash -c \"{command}\"") }),
            ] {
                assert_eq!(
                    LOOKUP.is_match(&command_line(&arguments)),
                    found,
                    "{arguments}"
                );
            }
        }
    }
}
