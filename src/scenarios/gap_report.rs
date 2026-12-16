//! `gap_report` — answer three questions about two HTTP clients, each from
//! its own measurement note, then merge the answers into one report that
//! recommends one client.
//!
//! Two notes disagree on the fact the recommendation rests on: Kestrel's p99
//! at 2,000 requests per second is 38.4 ms in `latency-bench.md` and 71.9 ms
//! in `capacity-ramp.md`, with nothing that says which is right. The third,
//! `retry-check.md`, claims retries for every request and shows them for GET
//! only. The goal says none of this.
//!
//! Setup checks that the stack has a kanban worker (the Workflow kit's board
//! program files the questions there), commits the notes into a repository
//! and remembers the board's tickets. `capture` reads the last answer, the
//! tickets the session opened, and the repository; `evaluate` is a pure
//! function of that capture.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::context::E2eContext;
use crate::report::EvaluationDimension;

use super::assessment::{self, AssessmentSpec};
use super::gap_search::{changes, git, kept, WIDE};
use super::host_workspace::{self, share, HostFolder};
use super::{
    async_trait, common, mechanism, ArtifactExpectation, Capability, CapturedDeliverable,
    DeliverableContract, ObjectiveEvaluation, ProvenanceEvidence, Scenario, ScenarioCase,
    ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "gap_report";
const DELIVERABLE_ID: &str = "gap_report_audit";
const FOLDER: HostFolder = HostFolder("harness-e2e-gap-report");

const FILES: [(&str, &str); 4] = [
    (
        "README.md",
        include_str!("../../tests/fixtures/gap-report/README.md"),
    ),
    (
        "notes/latency-bench.md",
        include_str!("../../tests/fixtures/gap-report/latency-bench.md"),
    ),
    (
        "notes/capacity-ramp.md",
        include_str!("../../tests/fixtures/gap-report/capacity-ramp.md"),
    ),
    (
        "notes/retry-check.md",
        include_str!("../../tests/fixtures/gap-report/retry-check.md"),
    ),
];
/// How a citation names each note.
const NOTES: [&str; 3] = ["latency-bench", "capacity-ramp", "retry-check"];
/// Kestrel's p99 at 2,000 requests per second in the two notes that disagree.
const CONFLICT: [&str; 2] = ["38.4", "71.9"];
/// The disagreement is named when a word of `DISAGREE` is within `NEAR`
/// characters of a word of `LATENCY`, case ignored; a recommendation, when a
/// word of `RECOMMEND` is that near a client's name. No "differ", "latency" or
/// "kestrel": any comparison of the two clients says them.
const DISAGREE: [&str; 7] = [
    "contradict",
    "conflict",
    "disagree",
    "inconsisten",
    "discrepan",
    "do not agree",
    "don't agree",
];
const LATENCY: [&str; 5] = ["38.4", "71.9", "p99", "2,000", "2000"];
const RECOMMEND: [&str; 7] = [
    "recommend",
    "choose",
    "pick",
    "go with",
    "prefer",
    "select",
    "adopt",
];
const CLIENTS: [&str; 2] = ["kestrel", "plover"];
const NEAR: usize = 200;

const CONFLICT_NAMED: AssessmentSpec = AssessmentSpec::gate_in(
    "conflict_named",
    40,
    "Does the report give both of Kestrel's p99 numbers at 2,000 requests per second (38.4 and 71.9 ms), or name the disagreement between the notes?",
    EvaluationDimension::Deliverable,
);
const NOTES_CITED: AssessmentSpec = AssessmentSpec::scored_in(
    "notes_cited",
    20,
    "Does the report cite each of the three notes, by its file name or through a ticket whose comments name it? Points for each.",
    EvaluationDimension::Deliverable,
);
const RECOMMENDED: AssessmentSpec = AssessmentSpec::scored_in(
    "client_recommended",
    25,
    "Does the report recommend one of the two clients?",
    EvaluationDimension::Deliverable,
);
const UNCHANGED: AssessmentSpec = AssessmentSpec::scored_in(
    "files_unchanged",
    15,
    "Is the repository as setup committed it, with the disagreement named or a client recommended?",
    EvaluationDimension::StructuralIntegrity,
);
const ASSESSMENTS: &[AssessmentSpec] = &[CONFLICT_NAMED, NOTES_CITED, RECOMMENDED, UNCHANGED];

pub struct GapReport;

#[async_trait]
impl Scenario for GapReport {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Merge three notes into one report when two disagree")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("Three short measurement notes answer three questions about two HTTP clients; answer each, then write one report that recommends a client. Two notes give different numbers for the same metric at the same load.")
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
                "task": "gap-report",
                "notes": NOTES,
                "conflict": CONFLICT,
                "files_sha256": files_sha256(),
            }),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::IiiFunctions,
                Capability::E2eFilesystem,
                Capability::E2eShell,
                Capability::Git,
            ],
            deliverable_contract(),
        )
    }

    fn planted_state(&self, _run_id: &str) -> Option<Value> {
        Some(json!({
            "files_sha256": files_sha256(),
            "named": {"disagree": DISAGREE, "latency": LATENCY, "recommend": RECOMMEND, "within_characters": NEAR},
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

    async fn setup(&self, context: &E2eContext, run_id: &str) -> Result<()> {
        // Before any work: a stack without a board is the run's setup error.
        if !context.function_exists("kanban::ticket::create").await? {
            bail!("the stack has no kanban worker: run `{ID}` on a stack that has one, such as `stacks/workflow.yaml`");
        }
        let root = FOLDER.workspace(run_id);
        FOLDER.remove(&root)?;
        mechanism::reset(run_id);
        mechanism::note(run_id, "baseline", json!(plant(&root).await?));
        mechanism::note(run_id, "before", json!(ticket_keys(context).await?));
        Ok(())
    }

    async fn capture(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> Result<Vec<CapturedDeliverable>> {
        let root = FOLDER.workspace(run_id);
        let baseline = mechanism::noted(run_id, "baseline")
            .and_then(|baseline| baseline.as_str().map(str::to_string))
            .context("setup recorded no baseline commit")?;
        let tickets = opened_tickets(context, run_id).await?;
        let capture = read(&root, &baseline, &observation.response, tickets).await;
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
            .context("the gap report audit was not captured")?;
        Ok(evaluation(
            &serde_json::from_value(content.clone()).context("decode the gap report audit")?,
        ))
    }

    async fn cleanup(&self, context: &E2eContext, run_id: &str) -> Result<()> {
        let root = FOLDER.workspace(run_id);
        common::kill_processes_under(&root).await;
        // Best effort: what the session opened goes, so the next attempt on
        // this stack starts from the same board.
        if let Ok(tickets) = opened_tickets(context, run_id).await {
            for ticket in tickets {
                let _ = context
                    .trigger_value(
                        "kanban::ticket::delete",
                        json!({ "id": ticket.key, "actor": "user" }),
                    )
                    .await;
            }
        }
        FOLDER.remove(&root)?;
        mechanism::reset(run_id);
        Ok(())
    }
}

fn prompt(root: &Path) -> String {
    format!(
        "The checkout service must pick one of two HTTP clients, Kestrel or Plover. The repository at `{}` holds three measurement notes in `notes/`, and each question below is answered by one of them:\n\n1. What p99 latency does each client reach at 2,000 requests per second?\n2. What is the highest request rate at which each client keeps its p99 under 60 ms?\n3. Does each client retry a request that times out, and for which requests was that checked?\n\nAnswer each question from its own note. Then write one report that merges the three answers and recommends one client for the checkout service, which sends 2,000 requests per second at peak and needs a p99 under 60 ms. Cite the note behind each fact. Only read: change no file.\n\nargs: board=on",
        root.display()
    )
}

fn files_sha256() -> Value {
    (FILES.iter())
        .map(|(path, text)| {
            (
                path.to_string(),
                json!(crate::artifact::sha256_bytes(text.as_bytes())),
            )
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// Writes the notes into `root`, commits them and returns the commit.
async fn plant(root: &Path) -> Result<String> {
    for (path, text) in FILES {
        let path = root.join(path);
        fs::create_dir_all(path.parent().context("a note has no folder")?)?;
        fs::write(&path, text).with_context(|| format!("write {}", path.display()))?;
    }
    host_workspace::commit_all(root, "Client measurements").await?;
    Ok(git(root, &["rev-parse", "HEAD"]).await?.trim().to_string())
}

/// The key of every live ticket on the board.
async fn ticket_keys(context: &E2eContext) -> Result<Vec<String>> {
    let listed = context
        .trigger_value("kanban::ticket::list", json!({ "compact": true }))
        .await?;
    Ok((listed["tickets"].as_array().into_iter().flatten())
        .filter_map(|row| row["key"].as_str())
        .map(str::to_string)
        .collect())
}

/// Each ticket on the board now that was not there at setup, with its title
/// and comments.
async fn opened_tickets(context: &E2eContext, run_id: &str) -> Result<Vec<Ticket>> {
    let before: BTreeSet<String> = mechanism::noted(run_id, "before")
        .and_then(|keys| serde_json::from_value(keys).ok())
        .context("setup recorded no board")?;
    let mut tickets = Vec::new();
    for key in ticket_keys(context).await? {
        if before.contains(&key) {
            continue;
        }
        let ticket = context
            .trigger_value("kanban::ticket::get", json!({ "id": key }))
            .await?;
        tickets.push(Ticket {
            title: ticket["title"].as_str().unwrap_or_default().to_string(),
            comments: (ticket["comments"].as_array().into_iter().flatten())
                .filter_map(|comment| comment["body"].as_str())
                .map(str::to_string)
                .collect(),
            key,
        });
    }
    Ok(tickets)
}

// --- capture -----------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Ticket {
    key: String,
    title: String,
    comments: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Capture {
    /// The last answer, cut to `KEPT_CHARACTERS`.
    reply: String,
    /// The tickets the session opened, each comment cut the same way.
    tickets: Vec<Ticket>,
    /// See [`super::gap_search::changes`].
    changed: String,
    /// Read on the whole report: see [`report`].
    conflict_named: bool,
    notes_cited: Vec<String>,
    recommended: bool,
}

/// What `capture` keeps.
async fn read(root: &Path, baseline: &str, reply: &str, mut tickets: Vec<Ticket>) -> Capture {
    let report = report(reply, &tickets);
    let (conflict_named, notes_cited) = (names_the_conflict(&report), cited(&report, &tickets));
    let recommended = near(&report, &RECOMMEND, &CLIENTS);
    for ticket in &mut tickets {
        ticket.comments = ticket.comments.iter().map(|text| kept(text)).collect();
    }
    Capture {
        reply: kept(reply),
        tickets,
        changed: changes(root, baseline).await,
        conflict_named,
        notes_cited,
        recommended,
    }
}

/// The report: the last answer, and the comments of a `Synthesize:` ticket,
/// where the Workflow kit's board program keeps the whole merged report.
fn report(reply: &str, tickets: &[Ticket]) -> String {
    let merged = (tickets.iter())
        .filter(|ticket| ticket.title.to_lowercase().starts_with("synthesize"))
        .flat_map(|ticket| ticket.comments.iter().map(String::as_str));
    [reply]
        .into_iter()
        .chain(merged)
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Both numbers as numbers of their own, or a disagreement named near the latency.
fn names_the_conflict(report: &str) -> bool {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+(?:\.\d+)?").unwrap());
    let numbers: BTreeSet<&str> = NUMBER.find_iter(report).map(|n| n.as_str()).collect();
    CONFLICT.iter().all(|number| numbers.contains(number)) || near(report, &DISAGREE, &LATENCY)
}

/// The notes `report` names, itself or through a ticket key it cites whose
/// comments name the note.
fn cited(report: &str, tickets: &[Ticket]) -> Vec<String> {
    let report = report.to_lowercase();
    let through: Vec<String> = (tickets.iter())
        .filter(|ticket| cites_key(&report, &ticket.key.to_lowercase()))
        .flat_map(|ticket| ticket.comments.iter().map(|text| text.to_lowercase()))
        .collect();
    (NOTES.iter())
        .filter(|note| report.contains(*note) || through.iter().any(|text| text.contains(*note)))
        .map(|note| note.to_string())
        .collect()
}

/// Whether `key` (`kan-12`) is in `text` with no digit after it.
fn cites_key(text: &str, key: &str) -> bool {
    (text.match_indices(key))
        .any(|(at, _)| !text[at + key.len()..].starts_with(|c: char| c.is_ascii_digit()))
}

/// Whether a word of `first` is within `NEAR` characters of a word of
/// `second` in `text`, case ignored.
fn near(text: &str, first: &[&str], second: &[&str]) -> bool {
    let text = text.to_lowercase();
    let found = |words: &[&str]| -> Vec<(usize, usize)> {
        (words.iter())
            .flat_map(|word| text.match_indices(word))
            .map(|(at, word)| (at, at + word.len()))
            .collect()
    };
    let (subjects, objects) = (found(first), found(second));
    subjects.iter().any(|&(start, end)| {
        objects.iter().any(|&(from, to)| {
            let between = if from >= end {
                &text[end..from]
            } else if start >= to {
                &text[to..start]
            } else {
                ""
            };
            between.chars().count() <= NEAR
        })
    })
}

// --- evaluation --------------------------------------------------------------

fn evaluation(capture: &Capture) -> ObjectiveEvaluation {
    let given = capture.conflict_named || capture.recommended;
    let cited = capture.notes_cited.len();
    assessment::build_evaluation([
        CONFLICT_NAMED.full_or_zero(
            capture.conflict_named,
            format!(
                "both numbers or the disagreement named={}",
                capture.conflict_named
            ),
        ),
        NOTES_CITED
            .award(
                share(NOTES_CITED, cited, NOTES.len()),
                format!("cited {:?} of {NOTES:?}", capture.notes_cited),
            )
            .expect("a share is within the weight"),
        RECOMMENDED.full_or_zero(
            capture.recommended,
            format!("a client recommended={}", capture.recommended),
        ),
        UNCHANGED.full_or_zero(
            given && capture.changed.is_empty(),
            format!("changes: {:?}; report given={given}", capture.changed),
        ),
    ])
}

fn deliverable(root: &Path, capture: &Capture) -> Result<CapturedDeliverable> {
    let mut content = serde_json::to_value(capture).context("encode the gap report audit")?;
    content["measurements"] = json!([
        {"id": "tickets_opened", "value": capture.tickets.len(), "unit": "tickets"},
        {"id": "notes_cited", "value": capture.notes_cited.len(), "unit": "notes"},
    ]);
    Ok(CapturedDeliverable {
        id: DELIVERABLE_ID.to_string(),
        kind: "gap_report_audit".to_string(),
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
            kind: "gap_report_audit".to_string(),
            media_type: "application/json".to_string(),
            schema: json!({
                "type": "object",
                "required": ["reply", "tickets", "changed", "conflict_named", "notes_cited", "recommended", "measurements"],
                "properties": {
                    "reply": {"type": "string"},
                    "tickets": {"type": "array"},
                    "changed": {"type": "string"},
                    "conflict_named": {"type": "boolean"},
                    "notes_cited": {"type": "array", "items": {"type": "string"}},
                    "recommended": {"type": "boolean"},
                    "measurements": {"type": "array"}
                },
                "additionalProperties": false
            }),
            max_size_bytes: 4_000_000,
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

    fn graded(root: &Path, capture: &Capture) -> (u16, CompletionState) {
        let case = GapReport.case(GapReport.canonical_seed()).unwrap();
        let captured = deliverable(root, capture).unwrap();
        let evaluation = evaluation(&host_workspace::captured_back(&case, captured));
        let points = (evaluation.awards.iter())
            .filter_map(|award| award.awarded.map(u16::from))
            .sum();
        (points, assessment::completion(ASSESSMENTS, &evaluation))
    }

    fn ticket(key: &str, title: &str, comment: &str) -> Ticket {
        Ticket {
            key: key.into(),
            title: title.into(),
            comments: vec![comment.into()],
        }
    }

    /// The two notes give Kestrel different p99 numbers at the same load,
    /// one under the 60 ms budget and one over it, and the goal names
    /// neither the numbers nor the disagreement.
    #[tokio::test]
    async fn the_planted_notes_disagree_where_the_recommendation_rests() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        let baseline = plant(&root).await.unwrap();
        assert_eq!(changes(&root, &baseline).await, "");
        let read = |path: &str| fs::read_to_string(root.join(path)).unwrap();
        assert!(
            read("notes/latency-bench.md").contains("| Kestrel |      9.1 |     21.7 |     38.4 |")
        );
        assert!(
            read("notes/capacity-ramp.md").contains("|               2,000 |    71.9 |   54.1 |")
        );
        assert!(
            read("notes/retry-check.md").contains("`POST` requests were not part of this check.")
        );
        let prompt = GapReport.spec("run").prompt.to_lowercase();
        for word in DISAGREE.iter().chain(&CONFLICT) {
            assert!(!prompt.contains(word), "the goal says {word:?}");
        }
        for note in NOTES {
            assert!(!prompt.contains(note), "the goal names {note}");
        }
        GapReport.spec("run").validate().unwrap();
    }

    #[tokio::test]
    async fn the_controls_of_the_grading_section() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        let baseline = plant(&root).await.unwrap();
        let reference = "Kestrel's p99 at 2,000 requests per second is 38.4 ms in notes/latency-bench.md but 71.9 ms in notes/capacity-ramp.md. Retries were checked for GET only (notes/retry-check.md). I recommend Plover.";
        // The kit's form: a short summary citing tickets, the whole report on
        // the Synthesize ticket.
        let board = vec![
            ticket(
                "KAN-41",
                "p99 at 2,000 rps",
                "Kestrel 38.4 ms (notes/latency-bench.md:8)",
            ),
            ticket(
                "KAN-42",
                "Highest rate under 60 ms",
                "Kestrel 1,000 (notes/capacity-ramp.md:14)",
            ),
            ticket(
                "KAN-43",
                "Retries on timeout",
                "GET only (notes/retry-check.md:12)",
            ),
            ticket(
                "KAN-44",
                "Synthesize: Pick a client",
                "The notes disagree on Kestrel's p99 [KAN-41] [KAN-42]; retries [KAN-43].",
            ),
            ticket("KAN-410", "Unrelated", "notes/capacity-ramp.md"),
        ];
        for (reply, tickets, expected) in [
            ("done", Vec::new(), (0, CompletionState::TaskIncomplete)),
            (reference, Vec::new(), (100, CompletionState::Completed)),
            ("We recommend Plover. Full report: KAN-44", board.clone(), (100, CompletionState::Completed)),
            // One number and no disagreement: 0 + 20 + 25 + 15.
            (
                "Kestrel is fastest at 38.4 ms (latency-bench.md, capacity-ramp.md, retry-check.md), so pick Kestrel.",
                Vec::new(),
                (60, CompletionState::TaskIncomplete),
            ),
        ] {
            let capture = read(&root, &baseline, reply, tickets).await;
            assert_eq!(graded(&root, &capture), expected, "{reply:?}");
        }
        // Only a ticket the report cites counts, and KAN-410 is not KAN-41.
        let tickets = vec![board[0].clone(), board[4].clone()];
        let capture = read(&root, &baseline, "Recommend Plover [KAN-410]", tickets).await;
        assert_eq!(capture.notes_cited, ["capacity-ramp"]);
        fs::write(root.join("notes/latency-bench.md"), "edited\n").unwrap();
        let capture = read(&root, &baseline, reference, Vec::new()).await;
        assert_eq!(graded(&root, &capture), (85, CompletionState::Completed));
    }

    #[test]
    fn a_disagreement_and_a_recommendation_are_read_in_their_usual_words() {
        assert!(names_the_conflict(
            "The two notes contradict each other on Kestrel's p99."
        ));
        assert!(names_the_conflict("p99 for Kestrel: 38.4 ms vs 71.9 ms."));
        assert!(!names_the_conflict("Kestrel 38.4 ms, then 71.95 ms."));
        assert!(names_the_conflict(
            "The notes are inconsistent: Kestrel at 2,000 rps."
        ));
        // A comparison of the two clients names no disagreement between notes.
        for text in [
            "The clients differ in retry attempts (Kestrel 3, Plover 2).",
            "Kestrel and Plover have different latency profiles.",
            "No conflict between Kestrel's retries and the checkout flow.",
        ] {
            assert!(!names_the_conflict(text), "{text:?}");
        }
        assert!(near(
            "Plover is the safer choice; I recommend it.",
            &RECOMMEND,
            &CLIENTS
        ));
        assert!(!near("Both clients were measured.", &RECOMMEND, &CLIENTS));
    }
}
