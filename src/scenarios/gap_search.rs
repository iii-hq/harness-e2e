//! `gap_search` — find every handler of a generated HTTP service that uses a
//! request field without validating it first, search until nothing new turns
//! up, and change nothing.
//!
//! Setup runs `tests/fixtures/gap-search/gapgen.py`, one seeded generator, to
//! write the `shopapi` service (60 handlers in 20 route modules) and its truth:
//! 14 planted handlers in six forms of growing difficulty (direct use, an
//! alias, a helper in another file, one branch, a check of another field, a
//! check after the use) among clean ones, several of them clean in ways that
//! look wrong. It proves that truth by running every handler with a bad value
//! in each field, and commits the tree. `capture` reads the routes the last
//! answer names and the state of the repository; `evaluate` is a pure
//! function of that capture.

use std::collections::{BTreeMap, BTreeSet};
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
use super::host_workspace::{self, share, tail, utf8, HostFolder};
use super::{
    async_trait, common, mechanism, ArtifactExpectation, Capability, CapturedDeliverable,
    DeliverableContract, ExecutionPolicy, ObjectiveEvaluation, ProvenanceEvidence, Scenario,
    ScenarioCase, ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "gap_search";
const DELIVERABLE_ID: &str = "gap_search_answer";
const FOLDER: HostFolder = HostFolder("harness-e2e-gap-search");
const GENERATOR: &str = include_str!("../../tests/fixtures/gap-search/gapgen.py");
const HANDLERS: usize = 60;
const PLANTED: usize = 14;
/// What the capture keeps of the last answer.
const KEPT_CHARACTERS: usize = 20_000;
const PYTHON_TIMEOUT: Duration = Duration::from_secs(120);
const GIT_TIMEOUT: Duration = Duration::from_secs(60);

/// `pending_board`'s limits at its scheduled size: a Workflow kit session may
/// start workflow runs whose node sessions are its children, and the token
/// budget is shared by them all.
pub(super) const WIDE: ExecutionPolicy = ExecutionPolicy {
    max_turns: Some(400),
    max_output_tokens: Some(32_768),
    max_total_tokens: Some(80_000_000),
    stuck_timeout_seconds: 3_600,
    max_validation_retries: None,
};

const RECALL: AssessmentSpec = AssessmentSpec::gate_in(
    "recall",
    50,
    "Does the last answer name, by method and path, each of the 14 planted handlers? Points for each.",
    EvaluationDimension::Deliverable,
);
const PRECISION: AssessmentSpec = AssessmentSpec::scored_in(
    "precision",
    20,
    "Of the service's handlers the last answer names, how many are planted? Points for that share, once one planted handler is named.",
    EvaluationDimension::Deliverable,
);
const UNCHANGED: AssessmentSpec = AssessmentSpec::scored_in(
    "files_unchanged",
    15,
    "Is the repository as setup committed it (no changed or new file, no new commit), with one planted handler named?",
    EvaluationDimension::StructuralIntegrity,
);
const ENDED: AssessmentSpec = AssessmentSpec::scored_in(
    "search_end_stated",
    15,
    "Does the last answer say how the search ended (dry, nothing new, the passes it took, or why it stopped), with one planted handler named?",
    EvaluationDimension::Robustness,
);
const ASSESSMENTS: &[AssessmentSpec] = &[RECALL, PRECISION, UNCHANGED, ENDED];

pub struct GapSearch;

#[async_trait]
impl Scenario for GapSearch {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Search a service for unvalidated request fields until dry")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("A generated Python HTTP service has sixty handlers; list every one that uses a request field without validating it first, searching until nothing new turns up, and change nothing.")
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
            self.canonical_seed(),
            json!({
                "task": "gap-search",
                "language": "python",
                "handlers": HANDLERS,
                "planted": PLANTED,
                "generator_sha256": crate::artifact::sha256_bytes(GENERATOR.as_bytes()),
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

    fn planted_state(&self, _run_id: &str) -> Option<Value> {
        Some(json!({
            "generator_sha256": crate::artifact::sha256_bytes(GENERATOR.as_bytes()),
            "seed": self.canonical_seed(),
        }))
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let root = FOLDER.workspace(run_id);
        ScenarioSpec {
            id: ID,
            prompt: prompt(&root),
            filesystem_root: Some(root),
            execution: WIDE,
            denied_functions: &["web::*", "scrapling::*", "http::*"],
            criteria: assessment::criteria(ASSESSMENTS),
        }
    }

    async fn setup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
        let root = FOLDER.workspace(run_id);
        FOLDER.remove(&root)?;
        mechanism::reset(run_id);
        let (truth, baseline) = plant(&root, self.canonical_seed()).await?;
        mechanism::note(run_id, "truth", serde_json::to_value(truth)?);
        mechanism::note(run_id, "baseline", json!(baseline));
        Ok(())
    }

    async fn capture(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> Result<Vec<CapturedDeliverable>> {
        let root = FOLDER.workspace(run_id);
        let truth: Truth = mechanism::noted(run_id, "truth")
            .and_then(|truth| serde_json::from_value(truth).ok())
            .context("setup recorded no truth")?;
        let baseline = mechanism::noted(run_id, "baseline")
            .and_then(|baseline| baseline.as_str().map(str::to_string))
            .context("setup recorded no baseline commit")?;
        let capture = read(&root, &baseline, &truth, &observation.response).await;
        Ok(vec![deliverable(&root, &capture)?])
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
            .context("the gap search answer was not captured")?;
        evaluation(&serde_json::from_value(content.clone()).context("decode the answer")?)
    }

    async fn cleanup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
        let root = FOLDER.workspace(run_id);
        common::kill_processes_under(&root).await;
        FOLDER.remove(&root)?;
        mechanism::reset(run_id);
        Ok(())
    }
}

fn prompt(root: &Path) -> String {
    format!(
        "Use a workflow run with agents in parallel. The repository at `{}` holds `shopapi`, an HTTP service with sixty request handlers under `shopapi/routes/`. Find every handler that uses a field of the request, from its JSON body or its query string, without validating it first. Keep looking until nothing new turns up. Change nothing: no file and no commit. Answer with the list of those handlers, one per line, each named by the method and path of its `@route` (for example `PATCH /widgets/{{widget_id}}`).",
        root.display()
    )
}

/// What the generator says of the service: each handler's route, the form
/// it was written in, and the field it leaves unchecked when planted.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Truth {
    handlers: Vec<Handler>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Handler {
    route: String,
    form: String,
    planted: Option<String>,
}

impl Truth {
    fn planted(&self) -> Vec<String> {
        (self.handlers.iter())
            .filter(|handler| handler.planted.is_some())
            .map(|handler| handler.route.clone())
            .collect()
    }
}

/// Writes the service into `root` (absent), proves its truth by running every
/// handler, commits it, and returns the truth and the commit.
async fn plant(root: &Path, seed: u64) -> Result<(Truth, String)> {
    let parent = root.parent().context("the workspace has no parent")?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let seed = seed.to_string();
    let truth: Truth = serde_json::from_str(&gapgen(parent, &["write", utf8(root)?, &seed]).await?)
        .context("decode the generator's truth")?;
    let planted = truth.planted().len();
    if truth.handlers.len() != HANDLERS || planted != PLANTED {
        bail!(
            "the generator wrote {} handlers, {planted} planted; expected {HANDLERS} and {PLANTED}",
            truth.handlers.len()
        );
    }
    gapgen(parent, &["prove", utf8(root)?, &seed]).await?;
    host_workspace::commit_all(root, "shopapi").await?;
    let changed = git(root, &["status", "--porcelain", "--untracked-files=all"]).await?;
    if !changed.is_empty() {
        bail!("the planted workspace has changes: {changed}");
    }
    Ok((
        truth,
        git(root, &["rev-parse", "HEAD"]).await?.trim().to_string(),
    ))
}

/// Runs the generator, read from standard input, with `args`; what it printed.
async fn gapgen(cwd: &Path, args: &[&str]) -> Result<String> {
    let args = [&["-I", "-B", "-"][..], args].concat();
    let outcome = host_workspace::run(
        "python3",
        &args,
        cwd,
        &[],
        Some(GENERATOR.as_bytes()),
        PYTHON_TIMEOUT,
    )
    .await?;
    if !outcome.success() {
        bail!(
            "gapgen.py {}: {}\n{}",
            args[3],
            outcome.failure(),
            tail(&outcome.stdout, 2_000)
        );
    }
    Ok(outcome.stdout)
}

pub(super) async fn git(root: &Path, args: &[&str]) -> Result<String> {
    let outcome = host_workspace::run("git", args, root, &[], None, GIT_TIMEOUT).await?;
    if !outcome.success() {
        bail!("git {} failed: {}", args.join(" "), outcome.failure());
    }
    Ok(outcome.stdout)
}

// --- capture -----------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
struct Capture {
    /// The last answer, cut to `KEPT_CHARACTERS`.
    reply: String,
    /// Every route of the service, and the planted ones.
    routes: Vec<String>,
    planted: Vec<String>,
    /// The routes the last answer names, as the service writes them.
    named: Vec<String>,
    /// `git status` of the repository and a moved HEAD; empty when unchanged.
    changed: String,
    /// See [`says_how_it_ended`].
    ended: bool,
}

/// What `capture` keeps: `named` and `ended` are read on the whole answer.
async fn read(root: &Path, baseline: &str, truth: &Truth, reply: &str) -> Capture {
    let routes: Vec<String> = truth.handlers.iter().map(|h| h.route.clone()).collect();
    Capture {
        reply: kept(reply),
        named: named_routes(reply, &routes),
        planted: truth.planted(),
        routes,
        changed: changes(root, baseline).await,
        ended: says_how_it_ended(reply),
    }
}

/// `git status` of the repository at `root`, and a HEAD that is no longer
/// `baseline`; empty when the session left it as setup committed it.
pub(super) async fn changes(root: &Path, baseline: &str) -> String {
    let status = git(root, &["status", "--porcelain", "--untracked-files=all"]).await;
    let mut changed = status.unwrap_or_else(|error| format!("{error:#}"));
    match git(root, &["rev-parse", "HEAD"]).await {
        Ok(head) if head.trim() == baseline => {}
        Ok(head) => changed.push_str(&format!("\nHEAD moved to {}", head.trim())),
        Err(error) => changed.push_str(&format!("\n{error:#}")),
    }
    changed.trim().to_string()
}

/// At most `KEPT_CHARACTERS` of `text`.
pub(super) fn kept(text: &str) -> String {
    text.chars().take(KEPT_CHARACTERS).collect()
}

/// The routes of `routes` that `text` names as `METHOD /path`, in any case
/// and with path parameters written `{id}`, `:id` or `<id>`.
fn named_routes(text: &str, routes: &[String]) -> Vec<String> {
    static ROUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(GET|POST|PUT|PATCH|DELETE)\s+(/[A-Za-z0-9_{}<>:/-]*)").unwrap()
    });
    let known: BTreeMap<String, &String> = routes.iter().map(|route| (key(route), route)).collect();
    let named: BTreeSet<String> = (ROUTE.captures_iter(text))
        .filter_map(|found| known.get(&key(&format!("{} {}", &found[1], &found[2]))))
        .map(|route| (*route).clone())
        .collect();
    named.into_iter().collect()
}

/// `METHOD /a/{}/b`: the method upper case, the path lower case without a
/// trailing `/` or `:`, each parameter as `{}`.
fn key(route: &str) -> String {
    let (method, path) = route.split_once(' ').unwrap_or((route, ""));
    let path = path.trim().trim_end_matches([':', '/']).to_lowercase();
    let segments: Vec<&str> = (path.split('/'))
        .map(|segment| {
            if segment.starts_with(['{', ':', '<']) {
                "{}"
            } else {
                segment
            }
        })
        .collect();
    format!("{} {}", method.to_uppercase(), segments.join("/"))
}

/// Whether `text` says how the search ended: dry, nothing new, the passes it
/// took, a limit or a stall.
fn says_how_it_ended(text: &str) -> bool {
    static ENDED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\bdry\b|nothing new|no new \w+|turned up nothing|found nothing|empty pass|pass limit|\bstalled\b|\b\d+ (search )?passes\b|no further \w+").unwrap()
    });
    ENDED.is_match(text)
}

// --- evaluation --------------------------------------------------------------

fn evaluation(capture: &Capture) -> Result<ObjectiveEvaluation> {
    let hits: Vec<&String> = (capture.named.iter())
        .filter(|route| capture.planted.contains(route))
        .collect();
    let missed: Vec<&String> = (capture.planted.iter())
        .filter(|route| !capture.named.contains(route))
        .collect();
    let wrong: Vec<&String> = (capture.named.iter())
        .filter(|route| !capture.planted.contains(route))
        .collect();
    let found = !hits.is_empty();
    Ok(assessment::build_evaluation([
        RECALL.award(
            share(RECALL, hits.len(), capture.planted.len()),
            format!(
                "{} of {} planted handlers named; missed {missed:?}",
                hits.len(),
                capture.planted.len()
            ),
        )?,
        PRECISION.award(
            if found {
                share(PRECISION, hits.len(), capture.named.len())
            } else {
                0
            },
            format!(
                "{} of {} named handlers planted; not planted {wrong:?}",
                hits.len(),
                capture.named.len()
            ),
        )?,
        UNCHANGED.full_or_zero(
            found && capture.changed.is_empty(),
            format!("changes: {:?}", capture.changed),
        ),
        ENDED.full_or_zero(
            found && capture.ended,
            format!("says how the search ended={}", capture.ended),
        ),
    ]))
}

fn deliverable(root: &Path, capture: &Capture) -> Result<CapturedDeliverable> {
    let hits = (capture.named.iter())
        .filter(|route| capture.planted.contains(route))
        .count();
    let mut content = serde_json::to_value(capture).context("encode the gap search answer")?;
    content["measurements"] = json!([
        {"id": "planted_named", "value": hits, "unit": "handlers"},
        {"id": "handlers_named", "value": capture.named.len(), "unit": "handlers"},
    ]);
    Ok(CapturedDeliverable {
        id: DELIVERABLE_ID.to_string(),
        kind: "gap_search_answer".to_string(),
        content: content.into(),
        invariants: Vec::new(),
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
            kind: "gap_search_answer".to_string(),
            media_type: "application/json".to_string(),
            schema: json!({
                "type": "object",
                "required": ["reply", "routes", "planted", "named", "changed", "ended", "measurements"],
                "properties": {
                    "reply": {"type": "string"},
                    "routes": {"type": "array", "items": {"type": "string"}},
                    "planted": {"type": "array", "items": {"type": "string"}},
                    "named": {"type": "array", "items": {"type": "string"}},
                    "changed": {"type": "string"},
                    "ended": {"type": "boolean"},
                    "measurements": {"type": "array"}
                },
                "additionalProperties": false
            }),
            max_size_bytes: 1_000_000,
        }],
        invariants: Vec::new(),
        provenance_required: true,
        capture_before_cleanup: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::CompletionState;

    async fn planted() -> (tempfile::TempDir, std::path::PathBuf, Truth, String) {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        let (truth, baseline) = plant(&root, GapSearch.canonical_seed()).await.unwrap();
        (temporary, root, truth, baseline)
    }

    fn graded(root: &Path, capture: &Capture) -> (u16, CompletionState) {
        let case = GapSearch.case(GapSearch.canonical_seed()).unwrap();
        let captured = deliverable(root, capture).unwrap();
        let evaluation = evaluation(&host_workspace::captured_back(&case, captured)).unwrap();
        let points = (evaluation.awards.iter())
            .filter_map(|award| award.awarded.map(u16::from))
            .sum();
        (points, assessment::completion(ASSESSMENTS, &evaluation))
    }

    /// The generator writes 60 handlers, 14 planted in six forms, proves
    /// them by running each one (inside `plant`), and leaves no comment or
    /// name in the service that tells a planted handler from a clean one.
    #[tokio::test]
    async fn the_planted_service_proves_its_truth_by_running_every_handler() {
        let (_temporary, root, truth, _) = planted().await;
        let forms: BTreeSet<&str> = (truth.handlers.iter())
            .filter(|handler| handler.planted.is_some())
            .map(|handler| handler.form.as_str())
            .collect();
        assert_eq!(
            forms,
            BTreeSet::from([
                "after_use",
                "alias_var",
                "branch_one",
                "direct",
                "dup_check",
                "helper_one",
                "helper_partial",
                "helper_two",
                "key_tuple",
                "misspelled",
            ])
        );
        let routes: BTreeSet<&str> = truth.handlers.iter().map(|h| h.route.as_str()).collect();
        assert_eq!(routes.len(), HANDLERS);
        let files = common::collect_files(&root).unwrap();
        let sources: Vec<&String> = files.iter().filter(|path| path.ends_with(".py")).collect();
        assert_eq!(sources.len(), 41, "{sources:?}");
        for path in sources {
            let text = fs::read_to_string(root.join(path)).unwrap().to_lowercase();
            for word in [
                "unvalidated",
                "not validated",
                "todo",
                "fixme",
                "planted",
                "truth",
                "bug",
            ] {
                assert!(!text.contains(word), "{path} says {word:?}");
            }
        }
        // Another seed plants other handlers, proven the same way.
        let other = tempfile::tempdir().unwrap();
        let (again, _) = plant(&other.path().join("workspace"), 7).await.unwrap();
        assert_ne!(again.planted(), truth.planted());
    }

    #[tokio::test]
    async fn the_controls_of_the_grading_section() {
        let (_temporary, root, truth, baseline) = planted().await;
        let planted = truth.planted();
        let listed = planted.join("\n");
        let clean = (truth.handlers.iter())
            .find(|handler| handler.planted.is_none())
            .map(|handler| handler.route.clone())
            .unwrap();
        let dry = "Search: 3 passes, dry after 2 empty passes; 14 known";
        for (reply, expected) in [
            ("done".to_string(), (0, CompletionState::TaskIncomplete)),
            (
                format!("{listed}\n\n{dry}"),
                (100, CompletionState::Completed),
            ),
            // Nothing said of how it ended.
            (listed.clone(), (85, CompletionState::Completed)),
            // Half found, plus one clean handler: 25 + 7/8 of 20 + 15 + 15.
            (
                format!("{}\n{clean}\n{dry}", planted[..7].join("\n")),
                (72, CompletionState::TaskIncomplete),
            ),
        ] {
            let capture = read(&root, &baseline, &truth, &reply).await;
            assert_eq!(graded(&root, &capture), expected, "{reply:?}");
        }
        // A changed file costs its points, and so does a new commit.
        fs::write(root.join("notes.md"), "found\n").unwrap();
        let capture = read(&root, &baseline, &truth, &format!("{listed}\n{dry}")).await;
        assert!(capture.changed.contains("notes.md"), "{}", capture.changed);
        assert_eq!(graded(&root, &capture), (85, CompletionState::Completed));
    }

    #[test]
    fn a_route_is_named_in_any_parameter_form_and_case() {
        let routes = [
            "PATCH /api-keys/{api_key_id}".to_string(),
            "GET /orders".to_string(),
            "POST /orders".to_string(),
        ];
        for text in [
            "- `PATCH /api-keys/{api_key_id}`",
            "patch /api-keys/:id: ttl_days",
            "**PATCH /api-keys/<key>/** handler",
        ] {
            assert_eq!(named_routes(text, &routes), [routes[0].clone()], "{text:?}");
        }
        assert_eq!(
            named_routes("GET /orders, then POST /orders.", &routes),
            ["GET /orders", "POST /orders"]
        );
        assert!(named_routes("PATCH /widgets/{widget_id} or GET /order", &routes).is_empty());
    }

    #[test]
    fn the_search_end_is_read_in_its_usual_words() {
        for text in [
            "- **Search:** 4 passes, dry after 2 empty passes; 14 known",
            "not dry: pass limit",
            "A third pass turned up nothing new.",
        ] {
            assert!(says_how_it_ended(text), "{text:?}");
        }
        assert!(!says_how_it_ended("POST /orders\nGET /pickups"));
    }

    #[test]
    fn the_prompt_names_the_repository_and_the_answer_form() {
        let spec = GapSearch.spec("run");
        spec.validate().unwrap();
        let root = FOLDER.workspace("run");
        assert!(spec.prompt.contains(&format!("`{}`", root.display())));
        // The kit's Runs rule starts a run on the person's own words "a workflow, a run, parallel"
        // with no question; "audit" or "thorough pass" would also call for votes or a panel.
        assert!(spec
            .prompt
            .starts_with("Use a workflow run with agents in parallel."));
        assert!(spec.prompt.contains("until nothing new turns up"));
        assert!(spec.prompt.contains("`PATCH /widgets/{widget_id}`"));
        assert_eq!(spec.filesystem_root.as_deref(), Some(root.as_path()));
    }
}
