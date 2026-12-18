//! Continuous benchmark renewal: the tests in four sets, and how far the
//! results on what nobody developed against fall from the results on what
//! everybody did.
//!
//! `config/benchmark-sets.json` names the sets. A run is **holdout** when its
//! test is reserved there or its case was drawn from a rotating seed (an
//! instance nobody developed against); else **live** when a live suite (the
//! problems found in real sessions) runs its test; else **regression** when a
//! regression suite runs it; else **development**.
//!
//! The generalization gap is known (regression and development) minus unseen
//! (holdout) completion, with the Newcombe 95% interval. Its level mixes
//! difficulty with overfitting; its change between two Harness versions of
//! the same model, over the tests both ran, does not: the known results
//! rising while the unseen fall is the signal of tuning to the benchmark.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::LazyLock;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{counted, Rate};
use crate::scenarios::ScenarioId;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Set {
    Regression,
    Development,
    Holdout,
    Live,
}

impl Set {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Regression => "regression",
            Self::Development => "development",
            Self::Holdout => "holdout",
            Self::Live => "live",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SetSummary {
    pub set: Option<Set>,
    /// Tests with a counted run in the set.
    pub scenarios: u64,
    pub runs: u64,
    /// Counted runs that completed.
    pub success: Rate,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score_mean: Option<f64>,
    /// The day of the newest execution with a run in the set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest: Option<String>,
}

/// Known minus unseen completion.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Gap {
    pub known: Rate,
    pub unseen: Rate,
    pub gap: f64,
    pub low: f64,
    pub high: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SubjectRenewal {
    pub sets: Vec<SetSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generalization_gap: Option<Gap>,
}

/// The gap between two Harness versions of one model, over the tests (and
/// kinds of case) both ran.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Overfitting {
    pub model: String,
    pub previous: String,
    pub current: String,
    pub scenarios: u64,
    pub known_change: f64,
    pub unseen_change: f64,
    /// Current gap minus previous, with its 95% interval.
    pub gap_change: f64,
    pub low: f64,
    pub high: f64,
    /// Known up, unseen down, and the gap's growth clear of zero.
    pub signal: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HoldoutState {
    pub renewed: String,
    pub age_days: i64,
    pub max_age_days: i64,
    pub max_exposures: u64,
    pub scenarios: u64,
    /// Executions that ran each reserved test: each one shows its outcome.
    pub exposures: BTreeMap<String, u64>,
    /// Older than its limit: renew it.
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Graduation {
    pub scenario: String,
    pub from: Set,
    pub to: Set,
    pub reason: String,
}

/// A development test every run of every subject completed in full: it no
/// longer tells versions apart.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Saturated {
    pub scenario: String,
    pub set: Option<Set>,
    pub runs: u64,
    pub subjects: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Renewal {
    pub sets: Vec<SetSummary>,
    /// Over the subjects that ran both known and unseen tests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generalization_gap: Option<Gap>,
    pub subjects: BTreeMap<String, SubjectRenewal>,
    pub overfitting: Vec<Overfitting>,
    pub holdout: HoldoutState,
    pub graduations: Vec<Graduation>,
    pub saturated: Vec<Saturated>,
}

#[derive(Deserialize)]
struct Config {
    regression: Suites,
    live: Suites,
    holdout: Holdout,
}

#[derive(Deserialize)]
struct Suites {
    suites: Vec<String>,
}

#[derive(Deserialize)]
struct Holdout {
    renewed: String,
    max_age_days: i64,
    max_exposures: u64,
    scenarios: BTreeSet<String>,
}

struct Sets {
    config: Config,
    regression: BTreeSet<String>,
    live: BTreeSet<String>,
}

static SETS: LazyLock<Sets> = LazyLock::new(|| {
    let config: Config = serde_json::from_str(include_str!("../../config/benchmark-sets.json"))
        .expect("config/benchmark-sets.json");
    let plan = crate::test_plan::embedded().ok();
    let of = |suites: &[String]| {
        suites
            .iter()
            .filter_map(|suite| plan.as_ref()?.materialize(suite).ok())
            .flat_map(|snapshot| snapshot.scenario_ids)
            .collect()
    };
    Sets {
        regression: of(&config.regression.suites),
        live: of(&config.live.suites),
        config,
    }
});

/// Whether a run's case was drawn from a rotating seed, not the test's own.
fn drawn(scenario: &str, case: Option<&str>) -> bool {
    let (Some(case), Ok(id)) = (case, scenario.parse::<ScenarioId>()) else {
        return false;
    };
    case.contains(":seed-") && case != format!("{scenario}:seed-{:016x}", id.canonical_seed())
}

fn set_of(scenario: &str, case: Option<&str>) -> Set {
    let sets = &*SETS;
    if sets.config.holdout.scenarios.contains(scenario) || drawn(scenario, case) {
        Set::Holdout
    } else if sets.live.contains(scenario) {
        Set::Live
    } else if sets.regression.contains(scenario) {
        Set::Regression
    } else {
        Set::Development
    }
}

struct Run {
    scenario: String,
    set: Set,
    model: String,
    harness: String,
    subject: String,
    execution: String,
    day: Option<String>,
    completed: bool,
    full: bool,
    score: Option<f64>,
}

fn runs<'a>(documents: impl IntoIterator<Item = &'a Value>) -> Vec<Run> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for document in documents {
        let subject = super::subject_of(document);
        let model = subject
            .split(" · harness ")
            .next()
            .unwrap_or_default()
            .to_owned();
        let harness = document["system_under_test"]["harness_version"]
            .as_str()
            .unwrap_or("unknown")
            .to_owned();
        let execution = &document["execution"];
        let day = execution["completed_at"]
            .as_str()
            .or(execution["started_at"].as_str())
            .and_then(|at| at.get(..10))
            .map(str::to_owned);
        for scenario in document["scenarios"].as_array().into_iter().flatten() {
            let Some(id) = scenario["scenario_id"].as_str() else {
                continue;
            };
            for run in scenario["runs"].as_array().into_iter().flatten() {
                let attempt = run["attempt_id"].as_str().unwrap_or_default();
                if !counted(run) || (!attempt.is_empty() && !seen.insert(attempt.to_owned())) {
                    continue;
                }
                let case = run["case_id"].as_str().or(scenario["case_id"].as_str());
                let score = run["score"].as_f64();
                let completed = run["completion"] == "completed";
                out.push(Run {
                    scenario: id.to_owned(),
                    set: set_of(id, case),
                    model: model.clone(),
                    harness: harness.clone(),
                    subject: subject.clone(),
                    execution: execution["execution_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    day: day.clone(),
                    completed,
                    full: completed && score.is_some_and(|s| s >= 100.0),
                    score,
                });
            }
        }
    }
    out
}

fn summaries(runs: &[&Run]) -> Vec<SetSummary> {
    [Set::Regression, Set::Development, Set::Holdout, Set::Live]
        .into_iter()
        .filter_map(|set| {
            let of = runs.iter().filter(|r| r.set == set).collect::<Vec<_>>();
            (!of.is_empty()).then(|| {
                let scores = of.iter().filter_map(|r| r.score).collect::<Vec<_>>();
                SetSummary {
                    set: Some(set),
                    scenarios: of
                        .iter()
                        .map(|r| &r.scenario)
                        .collect::<BTreeSet<_>>()
                        .len() as u64,
                    runs: of.len() as u64,
                    success: Rate::new(
                        of.iter().filter(|r| r.completed).count() as u64,
                        of.len() as u64,
                    ),
                    score_mean: (!scores.is_empty())
                        .then(|| scores.iter().sum::<f64>() / scores.len() as f64),
                    newest: of.iter().filter_map(|r| r.day.clone()).max(),
                }
            })
        })
        .collect()
}

fn success(runs: &[&Run], known: bool) -> Rate {
    let of = runs
        .iter()
        .filter(|r| (r.set == Set::Holdout) != known && r.set != Set::Live)
        .collect::<Vec<_>>();
    Rate::new(
        of.iter().filter(|r| r.completed).count() as u64,
        of.len() as u64,
    )
}

/// Known minus unseen with the Newcombe interval.
fn gap(runs: &[&Run]) -> Option<Gap> {
    let (known, unseen) = (success(runs, true), success(runs, false));
    let (d, low, high) = crate::release::difference(&unseen, &known)?;
    Some(Gap {
        known,
        unseen,
        gap: d,
        low,
        high,
    })
}

/// A version's parts as numbers, so 1.10 comes after 1.9.
fn version_key(version: &str) -> Vec<u64> {
    version
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect()
}

fn overfitting(runs: &[Run]) -> Vec<Overfitting> {
    let mut by_model = BTreeMap::<&str, BTreeMap<&str, Vec<&Run>>>::new();
    for run in runs.iter().filter(|r| r.set != Set::Live) {
        by_model
            .entry(&run.model)
            .or_default()
            .entry(&run.harness)
            .or_default()
            .push(run);
    }
    let mut out = Vec::new();
    for (model, versions) in by_model {
        // Only the versions that ran both known and unseen tests.
        let mut ordered = versions
            .into_iter()
            .filter(|(_, runs)| gap(runs).is_some())
            .collect::<Vec<_>>();
        ordered.sort_by_key(|(version, _)| version_key(version));
        // The newest pair of versions that both ran known and unseen tests in
        // common.
        let pair = ordered.windows(2).rev().find_map(|w| {
            let key = |r: &&Run| (r.scenario.clone(), r.set == Set::Holdout);
            let common = w[0]
                .1
                .iter()
                .map(key)
                .collect::<BTreeSet<_>>()
                .intersection(&w[1].1.iter().map(key).collect())
                .cloned()
                .collect::<BTreeSet<_>>();
            let keep = |i: usize| {
                w[i].1
                    .iter()
                    .copied()
                    .filter(|r| common.contains(&key(r)))
                    .collect::<Vec<_>>()
            };
            let (previous, current) = (keep(0), keep(1));
            let (Some(before), Some(after)) = (gap(&previous), gap(&current)) else {
                return None;
            };
            Some((w[0].0, w[1].0, before, after, common.len()))
        });
        let Some((previous, current, before, after, cases)) = pair else {
            continue;
        };
        // The MOVER interval of a difference of two differences.
        let (p, pl, ph) = (
            before.gap,
            before.gap - before.low,
            before.high - before.gap,
        );
        let (c, cl, ch) = (after.gap, after.gap - after.low, after.high - after.gap);
        let change = c - p;
        let low = change - (cl.powi(2) + ph.powi(2)).sqrt();
        let high = change + (ch.powi(2) + pl.powi(2)).sqrt();
        let known_change = after.known.rate.unwrap_or(0.0) - before.known.rate.unwrap_or(0.0);
        let unseen_change = after.unseen.rate.unwrap_or(0.0) - before.unseen.rate.unwrap_or(0.0);
        out.push(Overfitting {
            model: model.to_owned(),
            previous: previous.to_owned(),
            current: current.to_owned(),
            scenarios: cases as u64,
            known_change,
            unseen_change,
            gap_change: change,
            low,
            high,
            signal: known_change > 0.0 && unseen_change < 0.0 && low > 0.0,
        });
    }
    out
}

pub fn assess<'a>(documents: impl IntoIterator<Item = &'a Value>) -> Renewal {
    assess_on(documents, chrono::Utc::now().date_naive())
}

fn assess_on<'a>(
    documents: impl IntoIterator<Item = &'a Value>,
    today: chrono::NaiveDate,
) -> Renewal {
    let runs = runs(documents);
    let all = runs.iter().collect::<Vec<_>>();
    let mut by_subject = BTreeMap::<&str, Vec<&Run>>::new();
    for run in &runs {
        by_subject.entry(&run.subject).or_default().push(run);
    }
    let subjects = by_subject
        .iter()
        .map(|(subject, runs)| {
            (
                (*subject).to_owned(),
                SubjectRenewal {
                    sets: summaries(runs),
                    generalization_gap: gap(runs),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    // Pooled over the subjects that ran both, so a subject that ran only one
    // side does not tilt the other.
    let both = by_subject
        .values()
        .filter(|runs| gap(runs).is_some())
        .flatten()
        .copied()
        .collect::<Vec<_>>();

    let config = &SETS.config.holdout;
    let mut exposures = config
        .scenarios
        .iter()
        .map(|s| (s.clone(), BTreeSet::new()))
        .collect::<BTreeMap<_, _>>();
    for run in &runs {
        if let Some(executions) = exposures.get_mut(&run.scenario) {
            executions.insert(run.execution.clone());
        }
    }
    let exposures = exposures
        .into_iter()
        .map(|(s, e)| (s, e.len() as u64))
        .collect::<BTreeMap<_, _>>();
    let age_days = chrono::NaiveDate::parse_from_str(&config.renewed, "%Y-%m-%d")
        .map(|renewed| (today - renewed).num_days())
        .unwrap_or_default();

    let mut graduations = exposures
        .iter()
        .filter(|(_, n)| **n >= config.max_exposures)
        .map(|(scenario, n)| Graduation {
            scenario: scenario.clone(),
            from: Set::Holdout,
            to: Set::Development,
            reason: format!(
                "read in {n} executions: its outcomes are known; reserve another test in its place"
            ),
        })
        .collect::<Vec<_>>();
    let mut by_scenario = BTreeMap::<(&str, Set), Vec<&Run>>::new();
    for run in &runs {
        by_scenario
            .entry((&run.scenario, run.set))
            .or_default()
            .push(run);
    }
    for ((scenario, set), runs) in &by_scenario {
        let versions = runs.iter().map(|r| &r.harness).collect::<BTreeSet<_>>();
        if *set == Set::Live
            && runs.len() >= 5
            && versions.len() >= 2
            && runs.iter().all(|r| r.completed)
        {
            graduations.push(Graduation {
                scenario: (*scenario).to_owned(),
                from: Set::Live,
                to: Set::Regression,
                reason: format!(
                    "its problem stayed fixed in all {} runs over {} Harness versions",
                    runs.len(),
                    versions.len()
                ),
            });
        }
    }
    let saturated = by_scenario
        .iter()
        // A regression test is there to pass; a development test everyone
        // passes no longer measures an improvement.
        .filter(|((_, set), _)| *set == Set::Development)
        .filter_map(|((scenario, set), runs)| {
            let subjects = runs.iter().map(|r| &r.subject).collect::<BTreeSet<_>>();
            (runs.len() >= 30 && subjects.len() >= 2 && runs.iter().all(|r| r.full)).then(|| {
                Saturated {
                    scenario: (*scenario).to_owned(),
                    set: Some(*set),
                    runs: runs.len() as u64,
                    subjects: subjects.len() as u64,
                }
            })
        })
        .collect();

    Renewal {
        sets: summaries(&all),
        generalization_gap: gap(&both),
        subjects,
        overfitting: overfitting(&runs),
        holdout: HoldoutState {
            renewed: config.renewed.clone(),
            age_days,
            max_age_days: config.max_age_days,
            max_exposures: config.max_exposures,
            scenarios: config.scenarios.len() as u64,
            exposures,
            stale: age_days > config.max_age_days,
        },
        graduations,
        saturated,
    }
}

fn percent(rate: &Rate) -> String {
    match rate.rate {
        Some(p) => format!("{:.1}% ({}/{})", 100.0 * p, rate.k, rate.n),
        None => "—".into(),
    }
}

fn points(gap: &Gap) -> String {
    format!(
        "{:+.1} pp (95% CI {:+.1} to {:+.1})",
        100.0 * gap.gap,
        100.0 * gap.low,
        100.0 * gap.high
    )
}

pub fn text(renewal: &Renewal) -> String {
    if renewal.sets.is_empty() {
        return String::new();
    }
    let mut out = String::from("Benchmark renewal (completion of counted runs by set)\n");
    let rows = |sets: &[SetSummary], out: &mut String| {
        for s in sets {
            *out += &format!(
                "    {:<12} {:>3} tests {:>5} runs  {}\n",
                s.set.map(Set::as_str).unwrap_or_default(),
                s.scenarios,
                s.runs,
                percent(&s.success)
            );
        }
    };
    rows(&renewal.sets, &mut out);
    if let Some(g) = &renewal.generalization_gap {
        out += &format!(
            "  Generalization gap, known {} − unseen {}: {}\n",
            percent(&g.known),
            percent(&g.unseen),
            points(g)
        );
    }
    for (subject, s) in &renewal.subjects {
        if let Some(g) = &s.generalization_gap {
            out += &format!("  {subject}: gap {}\n", points(g));
        }
    }
    for o in &renewal.overfitting {
        out += &format!(
            "  {} harness {} → {} ({} tests in common): known {:+.1} pp, unseen {:+.1} pp, gap {:+.1} pp (95% CI {:+.1} to {:+.1}){}\n",
            o.model,
            o.previous,
            o.current,
            o.scenarios,
            100.0 * o.known_change,
            100.0 * o.unseen_change,
            100.0 * o.gap_change,
            100.0 * o.low,
            100.0 * o.high,
            if o.signal { " — tuned to the benchmark" } else { "" }
        );
    }
    let h = &renewal.holdout;
    out += &format!(
        "  Holdout: {} reserved tests, renewed {} ({} days ago, limit {}; exposures {}){}\n",
        h.scenarios,
        h.renewed,
        h.age_days,
        h.max_age_days,
        h.exposures
            .iter()
            .filter(|(_, n)| **n > 0)
            .map(|(s, n)| format!("{s} {n}"))
            .collect::<Vec<_>>()
            .join(", "),
        if h.stale { " — renew it" } else { "" }
    );
    for g in &renewal.graduations {
        out += &format!(
            "  {} {} → {}: {}\n",
            g.scenario,
            g.from.as_str(),
            g.to.as_str(),
            g.reason
        );
    }
    if !renewal.saturated.is_empty() {
        out += &format!(
            "  Saturated development tests (every run of every subject at 100): {}\n",
            renewal
                .saturated
                .iter()
                .map(|s| s.scenario.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    out + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn document(harness: &str, runs: &[(&str, Option<&str>, bool)]) -> Value {
        let scenarios = runs
            .iter()
            .enumerate()
            .map(|(i, (scenario, case, completed))| {
                json!({ "scenario_id": scenario, "runs": [{
                    "attempt_id": format!("{harness}-{i}"), "cause": "evaluated", "technical": "valid",
                    "case_id": case, "score": if *completed { 100 } else { 40 },
                    "completion": if *completed { "completed" } else { "task_incomplete" },
                }]})
            })
            .collect::<Vec<_>>();
        json!({ "execution": { "execution_id": harness, "completed_at": "2026-12-17T10:00:00Z" },
                "subject": { "provider": "p", "model": "m" },
                "system_under_test": { "harness_version": harness },
                "scenarios": scenarios })
    }

    #[test]
    fn reserved_tests_and_drawn_cases_are_unseen_and_the_gap_moving_apart_is_the_signal() {
        let canonical = format!(
            "timer_wake:seed-{:016x}",
            ScenarioId::TimerWake.canonical_seed()
        );
        assert_eq!(set_of("timer_wake", Some(&canonical)), Set::Regression);
        assert_eq!(
            set_of("timer_wake", Some("timer_wake:seed-0000000000000065")),
            Set::Holdout
        );
        assert_eq!(set_of("insert_record", None), Set::Holdout);
        assert_eq!(
            set_of("usage_turn_limit_after_failed_runner", None),
            Set::Live
        );
        assert_eq!(set_of("plain_answer", None), Set::Development);

        let known = |n: usize, ok: usize| (0..n).map(move |i| ("timer_wake", None, i < ok));
        let unseen = |n: usize, ok: usize| (0..n).map(move |i| ("insert_record", None, i < ok));
        let before = document(
            "1.9.0",
            &known(40, 30).chain(unseen(40, 30)).collect::<Vec<_>>(),
        );
        let after = document(
            "1.10.0",
            &known(40, 40).chain(unseen(40, 12)).collect::<Vec<_>>(),
        );
        // A version between that ran only known tests is no pair's.
        let between = document("1.9.5", &known(10, 10).collect::<Vec<_>>());
        let today = chrono::NaiveDate::from_ymd_opt(2027, 4, 1).unwrap();
        let renewal = assess_on([&before, &between, &after], today);
        let o = &renewal.overfitting[0];
        assert_eq!(
            (o.previous.as_str(), o.current.as_str()),
            ("1.9.0", "1.10.0")
        );
        assert!(o.signal && o.low > 0.0, "{o:?}");
        let g = renewal.subjects["p/m · harness 1.10.0"]
            .generalization_gap
            .as_ref()
            .unwrap();
        assert!((g.gap - 0.7).abs() < 1e-9);
        assert!(renewal.holdout.stale);
        assert_eq!(renewal.holdout.exposures["insert_record"], 2);
        assert_eq!(renewal.overfitting.len(), 1);
    }

    #[test]
    fn a_reserved_test_is_in_no_suite() {
        let scheduled = crate::test_plan::embedded().unwrap().scheduled().unwrap();
        for scenario in &SETS.config.holdout.scenarios {
            assert!(scenario.parse::<ScenarioId>().is_ok(), "{scenario}");
            assert!(
                !scheduled.contains(scenario),
                "{scenario} is reserved but a suite runs it: move it to development and reserve another"
            );
        }
        assert!(!SETS.regression.is_empty() && !SETS.live.is_empty());
    }
}
