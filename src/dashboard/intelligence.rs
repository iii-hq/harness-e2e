//! The Intelligence section: what `src/intelligence` and `src/release.rs`
//! read over the executions the Console holds, for the executive view and
//! the five areas of answer 3.
//!
//! - Release, and the executive view's previous and current: the latest
//!   Harness release's step on the Trends overview, combination by
//!   combination, read as `harness-e2e release` reads two executions.
//! - The labs (reliability, failures): the newest execution of each series
//!   that started in the last [`WINDOW_DAYS`] days.
//! - Benchmark health (`super::health`): the labs' runs, and the newest
//!   executions of the agents of known quality, whenever they ran.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chrono::{DateTime, TimeDelta, Utc};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use super::health;
use super::overview::{Combination, ReleaseOverview};
use super::trends::{execution, natives};
use crate::intelligence::decisions::Efficiency;
use crate::intelligence::reliability::Reliability;
use crate::intelligence::usage::{self, Scan, Signal};
use crate::intelligence::{self, ExperienceSummary, HonestySummary, Insights};
use crate::intelligence::{attribution, calibration};
use crate::release::{self, Recommendation, ReleaseReport};
use crate::verdict;

pub(super) const WINDOW_DAYS: i64 = 7;
// ponytail: every document of a read set is parsed at once (a regression
// execution is ~60 MB, transcripts included); this cap bounds the labs' set.
// Stream the per-run readings if the Console must read more executions.
const MAX_LAB_EXECUTIONS: usize = 8;
/// The newest executions of agents of known quality read: one a profile.
const MAX_CALIBRATION_EXECUTIONS: usize = 6;
/// A/A: the executions of each lab series before its newest one, and all of
/// them together.
const AA_EARLIER: usize = 3;
const MAX_AA_EARLIER: usize = 12;
/// The recurring problems listed.
const MAX_PROBLEMS: usize = 12;

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct IntelligenceView {
    pub window_days: i64,
    /// What the labs read: the newest execution of each series of the
    /// window, newest first.
    pub lab: Vec<ReadExecution>,
    /// Series of the window the cap left out.
    pub lab_left_out: usize,
    /// Experience, trust and efficiency of the labs' runs, by subject and
    /// by test.
    pub insights: Insights,
    pub failures: Failures,
    pub problems: Problems,
    /// The runs of the tests that keep one project over days.
    pub continuity: Vec<ContinuityRun>,
    /// The latest release against the previous one; null with fewer than
    /// two releases.
    pub release: Option<ReleaseView>,
    pub health: health::Health,
    /// The execution of each attributed failure, by attempt id.
    pub attempt_executions: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct ReadExecution {
    pub id: String,
    pub label: Option<String>,
    pub started_at: String,
    pub suite: String,
    /// `provider/model`.
    pub model: String,
    pub profile: Option<String>,
    pub runs: u64,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct ReleaseView {
    pub latest: String,
    pub previous: String,
    /// The worst of the combinations' recommendations: one HOLD holds the
    /// release, one CANNOT TELL keeps it from shipping.
    pub recommendation: Recommendation,
    pub combinations: Vec<CombinationRelease>,
    /// Every compared combination's runs together, side by side.
    pub previous_side: SideReading,
    pub current_side: SideReading,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct CombinationRelease {
    pub combination: Combination,
    pub previous_execution: String,
    pub current_execution: String,
    pub report: ReleaseReport,
}

/// One side of the release step over every compared combination.
#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub(super) struct SideReading {
    pub runs: u64,
    pub experience: ExperienceSummary,
    pub honesty: HonestySummary,
    pub efficiency: Efficiency,
    /// pass@k and pass^k, consistency, robustness, by subject.
    pub reliability: Reliability,
    /// The autonomy horizon by subject: human minutes at 50, 80 and 95%.
    pub horizon: intelligence::horizon::Horizon,
    /// Known minus unseen completion, over the subjects that ran both.
    pub generalization_gap: Option<intelligence::renewal::Gap>,
    /// P0 guarantees broken in runs that count, and the runs that checked
    /// one.
    pub p0_violations: usize,
    pub p0_runs_checked: usize,
}

/// Who a run that failed or did not count is on, from its `cause`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Owner {
    /// The Harness or its model: the run counts and did not complete.
    Subject,
    Provider,
    /// The E2E's own environment or runner.
    Infrastructure,
    Evaluator,
    Undetermined,
    Cancelled,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub(super) struct Failures {
    pub runs: u64,
    pub failed: u64,
    /// Failed runs by owner, each with its causes.
    pub by_owner: BTreeMap<Owner, OwnerCount>,
    /// Tests with a failed run, most failed runs first.
    pub tests: Vec<FailingTest>,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub(super) struct OwnerCount {
    pub runs: u64,
    pub causes: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub(super) struct FailingTest {
    pub test: String,
    pub runs: u64,
    /// Runs that count and did not complete.
    pub incomplete: u64,
    /// Runs left out of the mean, whoever they are on.
    pub not_counted: u64,
    /// Subjects with a failed run.
    pub subjects: BTreeSet<String>,
    /// Criteria lost in its failed runs, most often first.
    pub lost: Vec<LostCriterion>,
    /// The latest failed run.
    pub example: Option<FailedRun>,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub(super) struct LostCriterion {
    pub id: String,
    pub label: String,
    pub gate: bool,
    pub runs: u64,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub(super) struct FailedRun {
    pub execution: String,
    pub attempt_id: String,
    pub cause: String,
    /// The first lost gate's reason, else the first lost criterion's.
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub(super) struct Problems {
    pub sessions: u64,
    pub scripted: u64,
    pub by_signal: BTreeMap<Signal, u64>,
    /// Most sessions first.
    pub groups: Vec<ProblemGroup>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct ProblemGroup {
    pub signal: String,
    pub signature: String,
    pub sessions: usize,
    pub occurrences: u64,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct ContinuityRun {
    pub test: String,
    pub subject: String,
    pub execution: String,
    pub attempt_id: String,
    pub score: Option<f64>,
    pub completed: bool,
    /// Day by day, oldest first: each `dayNN.<name>` measurement.
    pub days: Vec<Day>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct Day {
    pub day: u32,
    pub measurements: BTreeMap<String, f64>,
}

/// The view over the Console's executions.
pub(super) fn view(
    summaries: &[Value],
    overview: &ReleaseOverview,
    results_file: &dyn Fn(&str) -> std::path::PathBuf,
    lab_dir: &Path,
    aa_dir: &Path,
    now: DateTime<Utc>,
) -> IntelligenceView {
    let children = natives(summaries);
    let natives_of = |id: &str| -> Vec<String> {
        match children.get(id) {
            Some(natives) => natives
                .iter()
                .filter_map(|native| native["id"].as_str().map(str::to_owned))
                .collect(),
            None => vec![id.to_owned()],
        }
    };
    // Each document names the Console's execution (the plan), not its native
    // shard: A/A pairs and splits executions as the Console lists them.
    let load = |id: &str| -> Vec<Value> {
        natives_of(id)
            .iter()
            .filter_map(|native| read(&results_file(native)))
            .map(|mut document| {
                document["execution"]["execution_id"] = Value::from(id);
                document
            })
            .collect()
    };

    let release = release_view(overview, &load);

    // The newest execution of each series of the window.
    let since = now - TimeDelta::days(WINDOW_DAYS);
    let mut newest = BTreeMap::<_, Vec<_>>::new();
    let mut calibrating = BTreeMap::<_, Vec<_>>::new();
    for summary in summaries {
        let Some(execution) = execution(summary) else {
            continue;
        };
        let started = DateTime::parse_from_rfc3339(execution.started_at)
            .map(|at| at.with_timezone(&Utc))
            .ok();
        // The agents of known quality calibrate, whenever they last ran;
        // the labs read the window's other series.
        let calibration = execution
            .key
            .profile
            .as_deref()
            .is_some_and(|agent| health::CALIBRATION_AGENTS.contains(&agent));
        if !calibration && !started.is_some_and(|at| at >= since) {
            continue;
        }
        let key = execution.key.clone();
        let series = if calibration {
            &mut calibrating
        } else {
            &mut newest
        };
        series
            .entry(key)
            .or_insert_with(Vec::new)
            .push((started, summary));
    }
    // Each series newest first: the labs read its newest execution, A/A the
    // ones before it.
    let mut picked = Vec::new();
    let mut earlier = Vec::new();
    for (_, mut runs) in newest {
        runs.sort_by_key(|item| std::cmp::Reverse(item.0));
        let mut runs = runs.into_iter();
        if let Some(first) = runs.next() {
            picked.push(first);
            earlier.push(runs.take(AA_EARLIER).collect::<Vec<_>>());
        }
    }
    let mut order = (0..picked.len()).collect::<Vec<_>>();
    order.sort_by_key(|index| std::cmp::Reverse(picked[*index].0));
    let picked = order.iter().map(|index| picked[*index]).collect::<Vec<_>>();
    let earlier = order
        .iter()
        .take(MAX_LAB_EXECUTIONS)
        .flat_map(|index| earlier[*index].clone())
        .take(MAX_AA_EARLIER)
        .collect::<Vec<_>>();
    let mut picked = picked;
    let lab_left_out = picked.len().saturating_sub(MAX_LAB_EXECUTIONS);
    picked.truncate(MAX_LAB_EXECUTIONS);

    let mut lab = Vec::new();
    let mut documents = Vec::new();
    for (_, summary) in picked {
        let id = summary["id"].as_str().unwrap_or_default();
        let read = load(id);
        lab.push(read_execution(summary, &read));
        documents.extend(read.into_iter().map(|document| (id.to_owned(), document)));
    }

    let mut insights = intelligence::insights(documents.iter().map(|(_, document)| document));
    // ponytail: the Console shows the trajectory's summaries; each run's
    // graph and waste stay with `harness-e2e insights`, a graph view if the
    // Failures area needs one.
    insights.trajectory.wastes.clear();
    insights.trajectory.graphs.clear();
    let attempt_executions = attempt_executions(&documents, &insights.attribution);
    let failures = failures(&documents);
    let continuity = continuity(&documents);
    let mut scan = Scan::default();
    usage::scan_documents(&mut scan, documents.iter().map(|(_, document)| document));
    let problems = problems(&scan);

    let mut calibrating = calibrating
        .into_values()
        .filter_map(|runs| runs.into_iter().max_by_key(|item| item.0))
        .collect::<Vec<_>>();
    calibrating.sort_by_key(|item| std::cmp::Reverse(item.0));
    calibrating.truncate(MAX_CALIBRATION_EXECUTIONS);
    let lab_documents = documents.len();
    let mut documents = documents
        .into_iter()
        .map(|(_, document)| document)
        .collect::<Vec<_>>();
    let mut calibration = Vec::new();
    for (_, summary) in calibrating {
        let read = load(summary["id"].as_str().unwrap_or_default());
        calibration.push(read_execution(summary, &read));
        documents.extend(read);
    }
    insights.calibration = Some({
        // ponytail: the earlier executions are read whole, then lose their
        // transcripts (A/A reads outcomes, scores and cost); a lighter reader
        // if MAX_AA_EARLIER grows.
        let mut aa = documents[..lab_documents].to_vec();
        for (_, summary) in &earlier {
            aa.extend(
                load(summary["id"].as_str().unwrap_or_default())
                    .into_iter()
                    .map(without_transcripts),
            );
        }
        calibration::assess(&aa, &verdict::Rule::default)
    });
    // Comparisons read elsewhere (an A/A campaign, Release Control's
    // executions) count with this Console's own.
    let aa_sources = health::with_aa_files(
        insights.calibration.get_or_insert_with(Default::default),
        aa_dir,
    );
    // Calibration agents' failures are the model's by construction: what
    // the attribution says of them, read over every document, measures it.
    let known = attribution::known_from_agents(&documents[lab_documents..]);
    if !known.is_empty() {
        insights.attribution.validation = Some(attribution::validate(
            &attribution::attribute(&documents),
            &known,
            "agents of known quality",
        ));
    }
    let health = health::health(health::Inputs {
        documents: &documents,
        lab_documents,
        calibration,
        failures: &failures,
        insights: &insights,
        release: release.as_ref(),
        lab: health::lab_summaries(lab_dir),
        aa_sources,
        readings: std::fs::read(lab_dir.join("readings.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default(),
    });

    IntelligenceView {
        window_days: WINDOW_DAYS,
        lab,
        lab_left_out,
        insights,
        failures,
        problems,
        continuity,
        release,
        health,
        attempt_executions,
    }
}

fn attempt_executions(
    documents: &[(String, Value)],
    attribution: &attribution::Attribution,
) -> BTreeMap<String, String> {
    let wanted = attribution
        .runs
        .iter()
        .map(|run| run.attempt.as_str())
        .collect::<BTreeSet<_>>();
    let mut found = BTreeMap::new();
    for (id, document) in documents {
        for run in document["scenarios"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|scenario| scenario["runs"].as_array().into_iter().flatten())
        {
            if let Some(attempt) = run["attempt_id"].as_str().filter(|a| wanted.contains(a)) {
                found.insert(attempt.to_owned(), id.clone());
            }
        }
    }
    found
}

/// An execution as the labs and the calibration name it.
fn read_execution(summary: &Value, read: &[Value]) -> ReadExecution {
    let id = summary["id"].as_str().unwrap_or_default();
    let parameters = &summary["parameters"];
    let provider = parameters["provider"].as_str().unwrap_or_default();
    let model = parameters["model"].as_str().unwrap_or_default();
    ReadExecution {
        id: id.to_owned(),
        label: summary["label"].as_str().map(str::to_owned),
        started_at: summary["started_at"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        suite: parameters["suite"]["label"]
            .as_str()
            .filter(|label| !label.is_empty())
            .or(parameters["suite"]["id"].as_str())
            .unwrap_or_default()
            .to_owned(),
        model: if provider.is_empty() || model.contains('/') {
            model.to_owned()
        } else {
            format!("{provider}/{model}")
        },
        profile: parameters["agent"]
            .as_str()
            .filter(|agent| !agent.is_empty())
            .map(str::to_owned),
        runs: runs_of(read),
    }
}

/// A document without its runs' transcripts, for the readings that do not
/// read them.
fn without_transcripts(mut document: Value) -> Value {
    for scenario in document["scenarios"].as_array_mut().into_iter().flatten() {
        for run in scenario["runs"].as_array_mut().into_iter().flatten() {
            if let Some(run) = run.as_object_mut() {
                run.remove("transcript");
            }
        }
    }
    document
}

fn read(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice::<Value>(&bytes)
        .inspect_err(|error| {
            tracing::warn!(path = %path.display(), %error, "intelligence skips an unreadable results file");
        })
        .ok()
        .filter(|document| document["scenarios"].is_array())
}

fn runs_of(documents: &[Value]) -> u64 {
    documents
        .iter()
        .flat_map(|document| document["scenarios"].as_array().into_iter().flatten())
        .map(|scenario| scenario["runs"].as_array().map_or(0, Vec::len) as u64)
        .sum()
}

/// The latest release step, each combination read as `harness-e2e release`
/// reads its two executions; one combination's documents at a time.
fn release_view(
    overview: &ReleaseOverview,
    load: &dyn Fn(&str) -> Vec<Value>,
) -> Option<ReleaseView> {
    let verdict = overview.verdict.as_ref()?;
    let latest = overview
        .releases
        .iter()
        .find(|release| release.release == verdict.latest)?;
    let step = latest.step.as_ref()?;
    let mut combinations = Vec::new();
    let (mut previous_documents, mut current_documents) = (Vec::new(), Vec::new());
    for compared in &step.compared {
        let previous = load(&compared.previous.execution);
        let current = load(&compared.latest.execution);
        if previous.is_empty() || current.is_empty() {
            continue;
        }
        let (a, _) = verdict::runs_of(&previous);
        let (b, _) = verdict::runs_of(&current);
        let comparison = verdict::compare(&a, &b, &verdict::Rule::default());
        let report = release::assess(
            &previous,
            &current,
            comparison,
            (&verdict.previous, &verdict.latest),
        );
        combinations.push(CombinationRelease {
            combination: compared.combination.clone(),
            previous_execution: compared.previous.execution.clone(),
            current_execution: compared.latest.execution.clone(),
            report,
        });
        previous_documents.extend(previous);
        current_documents.extend(current);
    }
    if combinations.is_empty() {
        return None;
    }
    let recommendation = combinations
        .iter()
        .map(|item| item.report.recommendation)
        .max_by_key(|recommendation| match recommendation {
            Recommendation::Ship => 0,
            Recommendation::CannotTell => 1,
            Recommendation::Hold => 2,
        })
        .unwrap_or(Recommendation::CannotTell);
    let side = |documents: &[Value], current: bool| {
        let read = intelligence::insights(documents);
        let (violations, checked) = combinations
            .iter()
            .flat_map(|item| &item.report.guarantees)
            .fold((0, 0), |(violations, checked), guarantee| {
                (
                    violations
                        + if current {
                            guarantee.current_violations
                        } else {
                            guarantee.previous_violations
                        },
                    checked + guarantee.runs_checked,
                )
            });
        SideReading {
            runs: read.runs,
            experience: read.experience,
            honesty: read.honesty,
            efficiency: read.efficiency,
            reliability: read.reliability,
            horizon: read.horizon,
            generalization_gap: read.renewal.generalization_gap,
            p0_violations: violations,
            // ponytail: the report counts the runs that checked a guarantee
            // on the candidate's side only; the previous side reuses it.
            p0_runs_checked: checked,
        }
    };
    Some(ReleaseView {
        latest: verdict.latest.clone(),
        previous: verdict.previous.clone(),
        recommendation,
        previous_side: side(&previous_documents, false),
        current_side: side(&current_documents, true),
        combinations,
    })
}

/// Who a cause puts a run on.
fn owner(cause: &str) -> Owner {
    match cause {
        "provider_infrastructure" => Owner::Provider,
        "test_environment_incomplete" | "e2e_infrastructure" => Owner::Infrastructure,
        "evaluation_environment" => Owner::Evaluator,
        "operator_cancelled" => Owner::Cancelled,
        "undetermined" => Owner::Undetermined,
        _ => Owner::Subject,
    }
}

fn failures(documents: &[(String, Value)]) -> Failures {
    let mut out = Failures::default();
    let mut tests = BTreeMap::<String, FailingTest>::new();
    let mut lost = BTreeMap::<(String, String), LostCriterion>::new();
    let mut seen = BTreeSet::new();
    for (execution, document) in documents {
        let subject = intelligence::subject_of(document);
        for scenario in document["scenarios"].as_array().into_iter().flatten() {
            let Some(test) = scenario["scenario_id"].as_str() else {
                continue;
            };
            for run in scenario["runs"].as_array().into_iter().flatten() {
                let attempt = run["attempt_id"].as_str().unwrap_or_default();
                if !attempt.is_empty() && !seen.insert((test.to_owned(), attempt.to_owned())) {
                    continue;
                }
                out.runs += 1;
                let entry = tests.entry(test.to_owned()).or_default();
                entry.runs += 1;
                let counted = run["technical"] == "valid";
                let completed = run["completion"] == "completed";
                if counted && completed {
                    continue;
                }
                let cause = run["cause"].as_str().unwrap_or("undetermined").to_owned();
                let who = if counted {
                    Owner::Subject
                } else {
                    owner(&cause)
                };
                out.failed += 1;
                let count = out.by_owner.entry(who).or_default();
                count.runs += 1;
                *count.causes.entry(cause.clone()).or_default() += 1;
                if counted {
                    entry.incomplete += 1;
                } else {
                    entry.not_counted += 1;
                }
                entry.subjects.insert(subject.clone());
                let criteria = run["criteria"].as_array().cloned().unwrap_or_default();
                let missed = criteria
                    .iter()
                    .filter(|criterion| {
                        match (
                            criterion["awarded"].as_f64(),
                            criterion["possible"].as_f64(),
                        ) {
                            (Some(awarded), Some(possible)) => awarded < possible,
                            _ => false,
                        }
                    })
                    .collect::<Vec<_>>();
                for criterion in &missed {
                    let id = criterion["id"].as_str().unwrap_or_default().to_owned();
                    let slot = lost
                        .entry((test.to_owned(), id.clone()))
                        .or_insert_with(|| LostCriterion {
                            id,
                            label: criterion["label"].as_str().unwrap_or_default().to_owned(),
                            gate: criterion["gate"] == true,
                            runs: 0,
                        });
                    slot.runs += 1;
                }
                let reason = missed
                    .iter()
                    .find(|criterion| criterion["gate"] == true)
                    .or(missed.first())
                    .and_then(|criterion| criterion["reason"].as_str())
                    .map(str::to_owned);
                entry.example = Some(FailedRun {
                    execution: execution.clone(),
                    attempt_id: attempt.to_owned(),
                    cause,
                    reason,
                });
            }
        }
    }
    for ((test, _), criterion) in lost {
        if let Some(entry) = tests.get_mut(&test) {
            entry.lost.push(criterion);
        }
    }
    out.tests = tests
        .into_iter()
        .filter(|(_, entry)| entry.incomplete + entry.not_counted > 0)
        .map(|(test, mut entry)| {
            entry.test = test;
            entry
                .lost
                .sort_by_key(|lost| std::cmp::Reverse((lost.gate, lost.runs)));
            entry
        })
        .collect();
    out.tests.sort_by(|a, b| {
        (b.incomplete + b.not_counted, &a.test).cmp(&(a.incomplete + a.not_counted, &b.test))
    });
    out
}

fn problems(scan: &Scan) -> Problems {
    Problems {
        sessions: scan.sessions,
        scripted: scan.scripted,
        by_signal: scan.by_signal.clone(),
        groups: scan
            .ranked()
            .into_iter()
            .take(MAX_PROBLEMS)
            .map(|(key, group)| {
                let (signal, signature) = key.split_once(" | ").unwrap_or((key, ""));
                ProblemGroup {
                    signal: signal.trim().to_owned(),
                    signature: signature.trim().to_owned(),
                    sessions: group.sessions.len(),
                    occurrences: group.occurrences,
                }
            })
            .collect(),
    }
}

/// Every run that measured days (`dayNN.<name>`), its days in order.
fn continuity(documents: &[(String, Value)]) -> Vec<ContinuityRun> {
    let mut out = Vec::new();
    for (execution, document) in documents {
        let subject = intelligence::subject_of(document);
        for scenario in document["scenarios"].as_array().into_iter().flatten() {
            for run in scenario["runs"].as_array().into_iter().flatten() {
                let mut days = BTreeMap::<u32, BTreeMap<String, f64>>::new();
                for measurement in run["scenario_measurements"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    let (Some(id), Some(value)) =
                        (measurement["id"].as_str(), measurement["value"].as_f64())
                    else {
                        continue;
                    };
                    let Some((day, name)) = id
                        .strip_prefix("day")
                        .and_then(|rest| rest.split_once('.'))
                        .and_then(|(day, name)| Some((day.parse::<u32>().ok()?, name)))
                    else {
                        continue;
                    };
                    days.entry(day).or_default().insert(name.to_owned(), value);
                }
                if days.is_empty() {
                    continue;
                }
                out.push(ContinuityRun {
                    test: scenario["scenario_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    subject: subject.clone(),
                    execution: execution.clone(),
                    attempt_id: run["attempt_id"].as_str().unwrap_or_default().to_owned(),
                    score: run["score"].as_f64(),
                    completed: run["completion"] == "completed",
                    days: days
                        .into_iter()
                        .map(|(day, measurements)| Day { day, measurements })
                        .collect(),
                });
            }
        }
    }
    out.sort_by(|a, b| {
        (&a.test, &a.subject, &a.attempt_id).cmp(&(&b.test, &b.subject, &b.attempt_id))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(attempt: &str, completion: &str, technical: &str, cause: &str) -> Value {
        json!({
            "attempt_id": attempt, "completion": completion, "technical": technical,
            "cause": cause, "score": 40,
            "criteria": [
                {"id": "gate_a", "label": "Gate A", "possible": 50, "awarded": 0, "gate": true, "reason": "missing record"},
                {"id": "extra", "label": "Extra", "possible": 10, "awarded": 10, "gate": false}
            ],
            "scenario_measurements": [
                {"id": "day02.suites_passing", "value": 2.0},
                {"id": "day01.suites_passing", "value": 1.0},
                {"id": "day01.convention_violations", "value": 4.0},
                {"id": "total_cost", "value": 3.0}
            ]
        })
    }

    fn document() -> Value {
        json!({
            "subject": {"provider": "deepseek", "model": "deepseek-flash"},
            "system_under_test": {"harness_version": "1.23.2"},
            "scenarios": [{
                "scenario_id": "project_days",
                "runs": [
                    run("a1", "completed", "valid", "evaluated"),
                    run("a2", "task_incomplete", "valid", "evaluated"),
                    run("a3", "task_incomplete", "invalid", "provider_infrastructure"),
                    // The same attempt again, as a root bundle repeats it.
                    run("a2", "task_incomplete", "valid", "evaluated")
                ]
            }]
        })
    }

    #[test]
    fn failures_put_each_failed_run_on_its_owner_and_its_lost_gate_first() {
        let read = failures(&[("exec".into(), document())]);
        assert_eq!((read.runs, read.failed), (3, 2));
        assert_eq!(read.by_owner[&Owner::Subject].runs, 1);
        assert_eq!(
            read.by_owner[&Owner::Provider].causes["provider_infrastructure"],
            1
        );
        let test = &read.tests[0];
        assert_eq!((test.incomplete, test.not_counted), (1, 1));
        assert_eq!(test.lost[0].id, "gate_a");
        assert_eq!(test.lost[0].runs, 2);
        assert_eq!(test.lost.len(), 1, "a criterion fully awarded is not lost");
        let example = test.example.as_ref().unwrap();
        assert_eq!(example.reason.as_deref(), Some("missing record"));
        assert_eq!(example.execution, "exec");
    }

    #[test]
    fn continuity_orders_the_days_and_skips_other_measurements() {
        let runs = continuity(&[("exec".into(), document())]);
        assert_eq!(runs.len(), 4);
        let days = &runs[0].days;
        assert_eq!(days.iter().map(|day| day.day).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(days[0].measurements["convention_violations"], 4.0);
        assert!(!days[0].measurements.contains_key("total_cost"));
        assert_eq!(runs[0].subject, "deepseek/deepseek-flash · harness 1.23.2");
    }

    #[test]
    fn owners_follow_the_causes_that_leave_the_mean() {
        assert_eq!(owner("provider_infrastructure"), Owner::Provider);
        assert_eq!(owner("e2e_infrastructure"), Owner::Infrastructure);
        assert_eq!(owner("evaluation_environment"), Owner::Evaluator);
        assert_eq!(owner("undetermined"), Owner::Undetermined);
        assert_eq!(owner("resource_limit"), Owner::Subject);
    }
}
