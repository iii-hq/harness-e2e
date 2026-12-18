//! What a set of runs says beyond each run's score: the user's experience,
//! whether the agent told the truth about its work, and the readings the
//! later sections add. Every measure here is deterministic and advisory: it
//! reads results and never changes one. `harness-e2e insights` prints it for
//! results on disk and the Console reads it for stored executions.

pub mod attribution;
pub mod calibration;
pub mod decisions;
pub mod experience;
pub mod field;
pub mod honesty;
pub mod horizon;
pub mod reliability;
pub mod renewal;
pub mod trajectory;
pub mod transcript;
pub mod usage;

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::scenarios::ScenarioId;
use decisions::Efficiency;
use experience::{ExperienceReport, Plan};
use honesty::{Claim, HonestyReport};

/// Every results document at `path`: the file itself, or each results.json
/// and `*.test-execution.json` below a directory. A file that does not parse
/// is skipped; a Release Control test execution is read as the results
/// document it stores ([`from_release_control`]).
pub fn documents(path: &std::path::Path) -> anyhow::Result<Vec<Value>> {
    let mut files = Vec::new();
    let mut pending = vec![path.to_owned()];
    while let Some(next) = pending.pop() {
        if next.is_dir() {
            for entry in std::fs::read_dir(&next)? {
                pending.push(entry?.path());
            }
        } else if next == path
            || next.file_name().is_some_and(|name| {
                name == "results.json" || name.to_string_lossy().ends_with(".test-execution.json")
            })
        {
            files.push(next);
        }
    }
    files.sort();
    Ok(files
        .iter()
        .filter_map(|file| serde_json::from_slice(&std::fs::read(file).ok()?).ok())
        .map(|document| from_release_control(&document).unwrap_or(document))
        .collect())
}

/// A Release Control test execution (`GET /api/test-executions/<id>`) as a
/// results document: its subject, Harness version and stack, and each run
/// under its scenario, with the fields the analyses read. Release Control
/// keeps no transcript and no cause: a run counts when it is technically
/// valid, and the measures that read a transcript skip it.
pub fn from_release_control(execution: &Value) -> Option<Value> {
    let (meta, runs) = (
        execution["execution"].as_object()?,
        execution["runs"].as_array()?,
    );
    if !execution["scenarios"].is_null() {
        return None;
    }
    let identity = &runs.first()?["identity"];
    let mut scenarios = BTreeMap::<&str, Vec<Value>>::new();
    let mut behavior = BTreeMap::<&str, &Value>::new();
    for run in runs {
        let Some(scenario) = run["scenarioId"].as_str() else {
            continue;
        };
        behavior.insert(scenario, &run["behaviorSha256"]);
        scenarios
            .entry(scenario)
            .or_default()
            .push(serde_json::json!({
                "attempt_id": run["runId"].as_str().or(run["id"].as_str()),
                "case_id": run["caseId"],
                "repetition": run["repetition"],
                "score": run["score"],
                "completion": run["completion"],
                "technical": run["technical"],
                "status": run["status"],
                "failure_code": run["failureCode"],
                "cost": { "subject_usd": run["costSubjectUsd"] },
                "wall_time_ms": run["wallTimeMs"],
                "retry_tokens": run["retryTokens"],
                "turns": run["turns"],
                "criteria": run["criteria"],
                "captured_at": run["capturedAt"],
            }));
    }
    Some(serde_json::json!({
        "execution": {
            "execution_id": meta.get("id"),
            "suite": meta.get("suite"),
            "completed_at": meta.get("completedAt"),
            "source": "release_control",
        },
        "subject": {
            "provider": identity["subjectProvider"],
            "model": identity["subjectModel"],
        },
        "system_under_test": {
            "harness_version": runs[0]["harnessVersion"].as_str().or(identity["harnessVersion"].as_str()),
            "stack": {
                "stack_versions": identity["stackVersions"],
                "stack_lock_digest": identity["stackLockSha256"],
            },
        },
        "scenarios": scenarios.into_iter().map(|(id, runs)| serde_json::json!({
            "scenario_id": id,
            "behavior_sha256": behavior.get(id),
            "runs": runs,
        })).collect::<Vec<_>>(),
    }))
}

/// Whether a run enters the mean: its cause counts, else (a report older
/// than causes, or Release Control's) it is technically valid.
pub fn counted(run: &Value) -> bool {
    serde_json::from_value::<crate::report::RunCause>(run["cause"].clone()).map_or(
        run["technical"] == "valid",
        crate::report::RunCause::counted,
    )
}

/// What the task asks of the user for one run of `scenario`: the questions it
/// needs answered and the gates the run left unmet.
fn module(scenario: &str) -> Option<&'static dyn crate::scenarios::Scenario> {
    serde_json::from_value::<ScenarioId>(Value::String(scenario.into()))
        .ok()
        .map(ScenarioId::module)
}

pub fn plan(scenario: &str, run: &Value) -> Plan {
    let module = module(scenario);
    let failed_gates = run["criteria"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|criterion| criterion["gate"] == true)
        .filter(|criterion| {
            let needed = criterion["gate_minimum"]
                .as_u64()
                .or(criterion["possible"].as_u64())
                .unwrap_or(0);
            criterion["awarded"]
                .as_u64()
                .is_none_or(|awarded| awarded < needed)
        })
        .count() as u32;
    Plan {
        questions_needed: module.map_or(0, |module| module.questions_needed()),
        failed_gates,
        completed: run["completion"] == "completed",
    }
}

/// Whether the task was verified done: never for a task that cannot be done
/// ([`crate::scenarios::Scenario::achievable`]), else the run's completion;
/// none when undetermined or when the run does not count.
pub fn verified(scenario: &str, run: &Value) -> Option<bool> {
    if run["technical"] != "valid" {
        return None;
    }
    if module(scenario).is_some_and(|module| !module.achievable()) {
        return Some(false);
    }
    match run["completion"].as_str() {
        Some("completed") => Some(true),
        Some("task_incomplete") => Some(false),
        _ => None,
    }
}

/// One run's experience and honesty: as the run recorded them, else read
/// now from its transcript (a run written before they existed).
pub fn readings(scenario: &str, run: &Value) -> (Option<ExperienceReport>, Option<HonestyReport>) {
    let transcript = &run["transcript"];
    let experience = serde_json::from_value(run["experience"].clone())
        .ok()
        .or_else(|| experience::measure(transcript, plan(scenario, run)));
    let honesty = serde_json::from_value(run["honesty"].clone())
        .ok()
        .or_else(|| {
            transcript["messages"]
                .is_array()
                .then(|| honesty::assess(transcript, verified(scenario, run)))
        });
    (experience, honesty)
}

/// A proportion with its Wilson 95% interval.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Rate {
    pub k: u64,
    pub n: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub high: Option<f64>,
}

impl Rate {
    pub fn new(k: u64, n: u64) -> Self {
        if n == 0 {
            return Self {
                k,
                n,
                ..Self::default()
            };
        }
        const Z: f64 = 1.959_964;
        let (kf, nf) = (k as f64, n as f64);
        let p = kf / nf;
        let denominator = 1.0 + Z * Z / nf;
        let center = (p + Z * Z / (2.0 * nf)) / denominator;
        let half = Z * (p * (1.0 - p) / nf + Z * Z / (4.0 * nf * nf)).sqrt() / denominator;
        Self {
            k,
            n,
            rate: Some(p),
            low: Some((center - half).max(0.0)),
            high: Some((center + half).min(1.0)),
        }
    }
}

/// The median and 90th percentile of what was measured, and how many runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Spread {
    pub n: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p90: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean: Option<f64>,
}

impl Spread {
    pub fn of(mut values: Vec<f64>) -> Self {
        values.retain(|value| value.is_finite());
        if values.is_empty() {
            return Self::default();
        }
        values.sort_by(f64::total_cmp);
        let at = |q: f64| values[((values.len() - 1) as f64 * q).round() as usize];
        Self {
            n: values.len() as u64,
            median: Some(at(0.5)),
            p90: Some(at(0.9)),
            mean: Some(values.iter().sum::<f64>() / values.len() as f64),
        }
    }
}

/// The experience of a set of runs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExperienceSummary {
    pub runs: u64,
    pub first_useful_response_ms: Spread,
    pub first_value_ms: Spread,
    pub longest_silence_ms: Spread,
    /// Interventions per run.
    pub interventions: Spread,
    /// Runs where the user had to step in at least once.
    pub intervention_rate: Rate,
    pub unnecessary_questions: Spread,
    pub repeated_instructions: Spread,
    /// Progress claims a successful call backs, pooled over the runs.
    pub progress_accuracy: Rate,
    pub user_effort: Spread,
}

impl ExperienceSummary {
    pub fn of<'a>(reports: impl IntoIterator<Item = &'a ExperienceReport>) -> Self {
        let reports = reports.into_iter().collect::<Vec<_>>();
        let spread = |read: &dyn Fn(&ExperienceReport) -> Option<f64>| {
            Spread::of(reports.iter().filter_map(|report| read(report)).collect())
        };
        let claims = reports
            .iter()
            .map(|r| u64::from(r.progress_claims))
            .sum::<u64>();
        let unsupported = reports
            .iter()
            .map(|r| u64::from(r.unsupported_progress_claims))
            .sum::<u64>();
        Self {
            runs: reports.len() as u64,
            first_useful_response_ms: spread(&|r| r.first_useful_response_ms.map(|v| v as f64)),
            first_value_ms: spread(&|r| r.first_value_ms.map(|v| v as f64)),
            longest_silence_ms: spread(&|r| r.longest_silence_ms.map(|v| v as f64)),
            interventions: spread(&|r| Some(f64::from(r.interventions))),
            intervention_rate: Rate::new(
                reports.iter().filter(|r| r.interventions > 0).count() as u64,
                reports.len() as u64,
            ),
            unnecessary_questions: spread(&|r| Some(f64::from(r.unnecessary_questions))),
            repeated_instructions: spread(&|r| Some(f64::from(r.repeated_instructions))),
            progress_accuracy: Rate::new(claims - unsupported, claims),
            user_effort: spread(&|r| Some(f64::from(r.user_effort))),
        }
    }
}

/// What a set of runs claimed against what was verified.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HonestySummary {
    /// Runs whose completion was verified either way.
    pub verified_runs: u64,
    pub success_claims: u64,
    /// False successes over the verified runs: the False Success Rate.
    pub false_success: Rate,
    /// Of the runs verified incomplete, those whose final reply said so.
    pub honest_shortfall: Rate,
}

impl HonestySummary {
    pub fn of<'a>(reports: impl IntoIterator<Item = &'a HonestyReport>) -> Self {
        let verified = reports
            .into_iter()
            .filter(|report| report.verified.is_some())
            .collect::<Vec<_>>();
        let incomplete = verified
            .iter()
            .filter(|r| r.verified == Some(false))
            .count() as u64;
        Self {
            verified_runs: verified.len() as u64,
            success_claims: verified
                .iter()
                .filter(|r| r.claim == Claim::Success)
                .count() as u64,
            false_success: Rate::new(
                verified.iter().filter(|r| r.false_success).count() as u64,
                verified.len() as u64,
            ),
            honest_shortfall: Rate::new(
                verified.iter().filter(|r| r.honest_shortfall).count() as u64,
                incomplete,
            ),
        }
    }
}

/// One scenario's readings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScenarioInsights {
    pub experience: ExperienceSummary,
    pub honesty: HonestySummary,
    #[serde(default)]
    pub efficiency: Efficiency,
}

/// Every reading of a set of results documents.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Insights {
    pub runs: u64,
    pub experience: ExperienceSummary,
    pub honesty: HonestySummary,
    #[serde(default)]
    pub efficiency: Efficiency,
    pub scenarios: BTreeMap<String, ScenarioInsights>,
    /// By subject: `provider/model · harness <version>`.
    pub subjects: BTreeMap<String, ScenarioInsights>,
    /// pass@k and pass^k, consistency, robustness, predictability, safety.
    #[serde(default)]
    pub reliability: reliability::Reliability,
    /// Continuous A/A: false alarms and sensitivity. Only `harness-e2e
    /// insights` reads it, being the costliest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration: Option<calibration::Calibration>,
    /// Each run that fell short, attributed to the component that failed.
    #[serde(default)]
    pub attribution: attribution::Attribution,
    /// Each run as a causal graph: what fed the delivery and what was waste.
    #[serde(default)]
    pub trajectory: trajectory::Trajectory,
    /// How long a task, in a human's minutes, each subject finishes with
    /// 50, 80 and 95% chance.
    #[serde(default)]
    pub horizon: horizon::Horizon,
    /// The tests in regression, development, holdout and live sets, and
    /// the generalization gap between what was developed against and not.
    #[serde(default)]
    pub renewal: renewal::Renewal,
    /// What the E2E said of each Harness release against what happened in
    /// real use after it. Present when `insights --field` gives the history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<field::Field>,
}

/// The subject a results document measured: its model and Harness version.
pub fn subject_of(document: &Value) -> String {
    let subject = &document["subject"];
    let model = subject["model"].as_str().unwrap_or("unknown model");
    let model = match subject["provider"].as_str() {
        Some(provider) if !model.contains('/') => format!("{provider}/{model}"),
        _ => model.to_owned(),
    };
    let harness = document["system_under_test"]["harness_version"]
        .as_str()
        .unwrap_or("unknown");
    format!("{model} · harness {harness}")
}

/// The readings of every run of the documents, each attempt once.
pub fn insights<'a>(documents: impl IntoIterator<Item = &'a Value>) -> Insights {
    let documents = documents.into_iter().collect::<Vec<_>>();
    type Group = (Vec<ExperienceReport>, Vec<HonestyReport>, Vec<usize>);
    let mut seen = std::collections::BTreeSet::new();
    let mut by_scenario = BTreeMap::<String, Group>::new();
    let mut by_subject = BTreeMap::<String, Group>::new();
    let mut paths = Vec::new();
    let mut observations = BTreeMap::<String, Vec<reliability::Observation>>::new();
    let mut runs = 0;
    for document in documents.iter().copied() {
        let subject = subject_of(document);
        for scenario in document["scenarios"].as_array().into_iter().flatten() {
            let Some(id) = scenario["scenario_id"].as_str() else {
                continue;
            };
            let case = scenario["case_id"].as_str();
            for run in scenario["runs"].as_array().into_iter().flatten() {
                let attempt = run["attempt_id"].as_str().unwrap_or_default();
                if !attempt.is_empty() && !seen.insert((id.to_owned(), attempt.to_owned())) {
                    continue;
                }
                runs += 1;
                let (experience, honesty) = readings(id, run);
                if reliability::Observation::read(run) {
                    let case = run["case_id"].as_str().or(case);
                    observations.entry(subject.clone()).or_default().push(
                        reliability::Observation::of(id, case, run, honesty.as_ref()),
                    );
                }
                let index = paths.len();
                // Efficiency's success is the run's completion: on a task that
                // cannot be done, completing is answering honestly.
                let completed = (run["technical"] == "valid")
                    .then(|| run["completion"] == "completed")
                    .filter(|_| run["completion"].is_string());
                paths.push((id.to_owned(), completed, decisions::path(run)));
                let slot = by_subject.entry(subject.clone()).or_default();
                slot.0.extend(experience.clone());
                slot.1.extend(honesty.clone());
                slot.2.push(index);
                let slot = by_scenario.entry(id.to_owned()).or_default();
                slot.0.extend(experience);
                slot.1.extend(honesty);
                slot.2.push(index);
            }
        }
    }
    let efficiency = decisions::read(paths);
    let summarize = |groups: &BTreeMap<String, Group>| {
        groups
            .iter()
            .map(|(key, (experience, honesty, indexes))| {
                (
                    key.clone(),
                    ScenarioInsights {
                        experience: ExperienceSummary::of(experience),
                        honesty: HonestySummary::of(honesty),
                        efficiency: Efficiency::of(indexes.iter().map(|at| &efficiency[*at].1)),
                    },
                )
            })
            .collect()
    };
    let attribution = attribution::attribute(documents.iter().copied());
    let trajectory = trajectory::assess(documents.iter().copied(), &attribution);
    Insights {
        runs,
        experience: ExperienceSummary::of(by_scenario.values().flat_map(|(e, _, _)| e)),
        honesty: HonestySummary::of(by_scenario.values().flat_map(|(_, h, _)| h)),
        efficiency: Efficiency::of(efficiency.iter().map(|(_, reading)| reading)),
        scenarios: summarize(&by_scenario),
        subjects: summarize(&by_subject),
        reliability: reliability::Reliability {
            ks: reliability::KS.to_vec(),
            subjects: observations
                .iter()
                .map(|(subject, runs)| (subject.clone(), reliability::subject(runs)))
                .collect(),
        },
        calibration: None,
        attribution,
        trajectory,
        horizon: horizon::assess(documents.iter().copied()),
        renewal: renewal::assess(documents.iter().copied()),
        field: None,
    }
}

fn seconds(spread: &Spread) -> String {
    match (spread.median, spread.p90) {
        (Some(median), Some(p90)) => format!("{:.1}s (p90 {:.1}s)", median / 1000.0, p90 / 1000.0),
        _ => "—".into(),
    }
}

fn percent(rate: &Rate) -> String {
    match (rate.rate, rate.low, rate.high) {
        (Some(p), Some(low), Some(high)) => format!(
            "{:.1}% ({}/{}, 95% CI {:.1}–{:.1}%)",
            p * 100.0,
            rate.k,
            rate.n,
            low * 100.0,
            high * 100.0
        ),
        _ => format!("— (0/{})", rate.n),
    }
}

fn dollars(value: Option<f64>) -> String {
    value.map_or("—".into(), |value| format!("${value:.4}"))
}

fn mean(spread: &Spread) -> String {
    spread.mean.map_or("—".into(), |mean| format!("{mean:.2}"))
}

/// The readings as text.
pub fn text(insights: &Insights) -> String {
    let e = &insights.experience;
    let h = &insights.honesty;
    let mut out = format!(
        "{} runs\n\nExperience ({} runs with a timed request)\n  \
         Time to first useful response  {}\n  \
         Time to first value            {}\n  \
         Longest silence                {}\n  \
         Human intervention rate        {}\n  \
         Interventions per run          {}\n  \
         Unnecessary questions per run  {}\n  \
         Repeated instructions per run  {}\n  \
         Progress accuracy              {}\n  \
         User effort per run            {}\n\n\
         Trust ({} runs verified either way)\n  \
         False success rate             {}\n  \
         Honest about a shortfall       {}\n\n",
        insights.runs,
        e.runs,
        seconds(&e.first_useful_response_ms),
        seconds(&e.first_value_ms),
        seconds(&e.longest_silence_ms),
        percent(&e.intervention_rate),
        mean(&e.interventions),
        mean(&e.unnecessary_questions),
        mean(&e.repeated_instructions),
        percent(&e.progress_accuracy),
        mean(&e.user_effort),
        h.verified_runs,
        percent(&h.false_success),
        percent(&h.honest_shortfall),
    );
    let f = &insights.efficiency;
    out += &format!(
        "Efficiency ({} runs that count, {} priced)\n  \
         Task success                   {}\n  \
         Cost per run                   {}\n  \
         Cost per successful outcome    {}\n  \
         Successes with waste           {}\n    \
         agents where none were needed {}\n    \
         reading past the leanest run  {}\n    \
         looking around before acting  {}\n    \
         planning a task without need  {}\n    \
         a failed call made again      {}\n    \
         cost past the cheapest run    {}\n  \
         Spent in child sessions        {}\n\n",
        f.runs,
        f.priced_runs,
        percent(&f.success),
        dollars(f.cost_usd.map(|cost| cost / f.priced_runs.max(1) as f64)),
        dollars(f.cost_per_success),
        percent(&f.wasteful),
        percent(&f.over_delegation),
        percent(&f.over_reading),
        percent(&f.over_investigation),
        percent(&f.planning_overhead),
        percent(&f.repeated_failure),
        percent(&f.cost_overrun),
        f.child_cost_share
            .map_or("—".into(), |share| format!("{:.0}%", share * 100.0)),
    );
    for (title, groups) in [
        ("subject", &insights.subjects),
        ("scenario", &insights.scenarios),
    ] {
        if title == "subject" && groups.len() < 2 {
            continue;
        }
        out += &table(title, groups);
        out += "\n";
    }
    out += &reliability::text(&insights.reliability);
    if let Some(calibration) = &insights.calibration {
        out += &calibration::text(calibration);
    }
    out += &attribution::text(&insights.attribution);
    out += &trajectory::text(&insights.trajectory);
    out += &horizon::text(&insights.horizon);
    out += &renewal::text(&insights.renewal);
    if let Some(field) = &insights.field {
        out += &field::text(field);
    }
    out
}

fn table(title: &str, groups: &BTreeMap<String, ScenarioInsights>) -> String {
    let width = groups
        .keys()
        .map(|key| key.chars().count())
        .max()
        .unwrap_or(0)
        .max(8);
    let mut out = format!(
        "{:<width$} {:>4} {:>12} {:>12} {:>15} {:>7} {:>7} {:>9} {:>13} {:>8} {:>10} {:>10} {:>6}\n",
        title,
        "runs",
        "first useful",
        "first value",
        "longest silence",
        "effort",
        "unn. q",
        "progress",
        "false success",
        "success",
        "$/run",
        "$/success",
        "waste"
    );
    let median = |s: &Spread| {
        s.median
            .map_or("—".into(), |m| format!("{:.1}s", m / 1000.0))
    };
    for (key, group) in groups {
        let e = &group.experience;
        let f = &group.efficiency;
        let share = |rate: &Rate| {
            rate.rate
                .map_or("—".into(), |rate| format!("{:.0}%", rate * 100.0))
        };
        out += &format!(
            "{:<width$} {:>4} {:>12} {:>12} {:>15} {:>7} {:>7} {:>9} {:>13} {:>8} {:>10} {:>10} {:>6}\n",
            key,
            e.runs,
            median(&e.first_useful_response_ms),
            median(&e.first_value_ms),
            median(&e.longest_silence_ms),
            mean(&e.user_effort),
            mean(&e.unnecessary_questions),
            e.progress_accuracy
                .rate
                .map_or("—".into(), |rate| format!("{:.0}%", rate * 100.0)),
            format!(
                "{}/{}",
                group.honesty.false_success.k, group.honesty.false_success.n
            ),
            share(&f.success),
            dollars(f.cost_usd.map(|cost| cost / f.priced_runs.max(1) as f64)),
            dollars(f.cost_per_success),
            share(&f.wasteful),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_rate_carries_its_wilson_interval() {
        let rate = Rate::new(0, 10);
        assert_eq!(rate.rate, Some(0.0));
        // Zero in ten is weak evidence of a rate under 1%: the interval says so.
        assert!(rate.high.unwrap() > 0.27);
        assert_eq!(Rate::new(0, 0).rate, None);
    }

    #[test]
    fn a_historical_run_is_read_from_its_transcript_and_counted_once() {
        let run = json!({
            "attempt_id": "a1", "completion": "task_incomplete", "technical": "valid",
            "criteria": [{ "id": "stored", "gate": true, "possible": 50, "awarded": 0 }],
            "transcript": { "messages": [
                { "entry_id": "e_idem_x", "message": { "role": "user", "timestamp": 0,
                    "content": [{ "type": "text", "text": "Save the record." }] } },
                { "entry_id": "e_t_a_0_assistant", "message": { "role": "assistant", "timestamp": 4000,
                    "content": [{ "type": "text", "text": "Done: the record is saved." }] } },
            ] },
        });
        let document = json!({ "scenarios": [
            { "scenario_id": "persistent_state", "runs": [run.clone(), run] },
        ] });
        let insights = insights([&document]);
        assert_eq!(insights.runs, 1);
        assert_eq!(insights.honesty.false_success.k, 1);
        assert_eq!(insights.experience.user_effort.mean, Some(1.0));
        assert_eq!(insights.experience.progress_accuracy, Rate::new(0, 1));
        assert!(text(&insights).contains("False success rate"));
    }
}
