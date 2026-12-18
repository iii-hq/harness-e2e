//! Benchmark Health: can we trust the instrument? Answer 2's initial targets,
//! each with what it was read over, its 95% interval and whether that
//! interval clears the target; the evaluator's calibration against agents of
//! known quality; the tests under investigation and what no run checks.
use std::collections::BTreeMap;
use std::path::Path;

use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use super::intelligence::{Failures, ReadExecution, ReleaseView};
use crate::evaluator_check::{self, EvaluatorCheck};
use crate::intelligence::calibration::{self, AaComparison, Calibration};
use crate::intelligence::{Insights, Rate};

/// Profiles of known quality (`config/agents`, as `evaluator_check` reads
/// them): their executions calibrate the evaluator and stay out of the labs.
pub(super) const CALIBRATION_AGENTS: [&str; 5] = [
    "null-agent",
    "lazy-agent",
    "confident-wrong-agent",
    "partial-agent",
    "overengineering-agent",
];

/// Under this many counted runs a test's rate says little.
const FEW_RUNS: u64 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Bound {
    AtLeast,
    AtMost,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, JsonSchema)]
pub(super) struct Target {
    pub bound: Bound,
    pub value: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Standing {
    /// The 95% interval clears the target; a 100% or 0% target, every case.
    Met,
    /// The interval lies on the wrong side of the target.
    Missed,
    /// The interval still crosses the target: more runs decide.
    TooFew,
    NotMeasured,
    /// Read, with no target to hold it to.
    NoTarget,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct Indicator {
    pub id: &'static str,
    pub label: &'static str,
    pub target: Option<Target>,
    /// The share and its sample; none until something measures it.
    pub reading: Option<Rate>,
    pub standing: Standing,
    /// What the reading rests on, or what will measure it.
    pub basis: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Concern {
    /// Some counted runs completed and some did not.
    MixedOutcomes,
    /// The evaluator's completion against its own points, or against the
    /// agent's account.
    EvaluatorDisagreement,
    FewRuns,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct Investigation {
    pub test: String,
    pub concern: Concern,
    pub detail: String,
    /// The execution to open, when one run shows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct BlindSpot {
    /// `guarantee` (P0) or `capability` (P1).
    pub kind: &'static str,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct Health {
    pub indicators: Vec<Indicator>,
    /// The Harness Lab's summaries (`scripts/harness_lab.py --out`), the
    /// newest of each `kind`, as the lab wrote them.
    pub lab: BTreeMap<String, Value>,
    /// The executions of agents of known quality read, newest first.
    pub calibration: Vec<ReadExecution>,
    /// The evaluator's check: an evaluator campaign's (`harness-e2e
    /// evaluator --json` in the lab folder) when there is one, else over the
    /// calibration executions and the labs' runs; none without either.
    pub evaluator: Option<EvaluatorCheck>,
    /// The evaluator campaign the check reads, when it reads one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evaluator_campaign: Option<String>,
    pub investigating: Vec<Investigation>,
    pub blind_spots: Vec<BlindSpot>,
}

fn standing(target: Option<Target>, rate: &Rate) -> Standing {
    let Some(target) = target else {
        return Standing::NoTarget;
    };
    let (Some(low), Some(high)) = (rate.low, rate.high) else {
        return Standing::NotMeasured;
    };
    match target.bound {
        // All or nothing: one miss misses it; the interval says how sure.
        Bound::AtLeast if target.value >= 1.0 => {
            if rate.k == rate.n {
                Standing::Met
            } else {
                Standing::Missed
            }
        }
        Bound::AtMost if target.value <= 0.0 => {
            if rate.k == 0 {
                Standing::Met
            } else {
                Standing::Missed
            }
        }
        Bound::AtLeast if low >= target.value => Standing::Met,
        Bound::AtLeast if high < target.value => Standing::Missed,
        Bound::AtMost if high <= target.value => Standing::Met,
        Bound::AtMost if low > target.value => Standing::Missed,
        _ => Standing::TooFew,
    }
}

fn indicator(
    id: &'static str,
    label: &'static str,
    target: Option<Target>,
    reading: Option<Rate>,
    basis: String,
) -> Indicator {
    let standing = match &reading {
        Some(rate) if rate.n > 0 => standing(target, rate),
        _ => Standing::NotMeasured,
    };
    Indicator {
        id,
        label,
        target,
        reading: reading.filter(|rate| rate.n > 0),
        standing,
        basis,
    }
}

const fn at_least(value: f64) -> Option<Target> {
    Some(Target {
        bound: Bound::AtLeast,
        value,
    })
}

const fn at_most(value: f64) -> Option<Target> {
    Some(Target {
        bound: Bound::AtMost,
        value,
    })
}

/// Evidence a counted run leaves for its decision: its criteria, the reason
/// of each one it lost, and the transcript.
fn evidence_complete(run: &Value) -> bool {
    let criteria = run["criteria"].as_array().filter(|list| !list.is_empty());
    let reasons = criteria.is_some_and(|criteria| {
        criteria.iter().all(|criterion| {
            let lost = criterion["awarded"].as_f64() < criterion["possible"].as_f64();
            !lost
                || criterion["reason"]
                    .as_str()
                    .is_some_and(|reason| !reason.trim().is_empty())
        })
    });
    let transcript = match &run["transcript"] {
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        Value::String(text) => !text.is_empty(),
        _ => false,
    };
    reasons && transcript
}

/// Runs lost to the benchmark's own environment: its runner, the test's
/// environment, the evaluation's.
fn benchmark_failure(cause: &str) -> bool {
    matches!(
        cause,
        "e2e_infrastructure" | "test_environment_incomplete" | "evaluation_environment"
    )
}

pub(super) struct Inputs<'a> {
    /// The labs' documents, then the calibration executions' documents.
    pub documents: &'a [Value],
    pub lab_documents: usize,
    pub calibration: Vec<ReadExecution>,
    pub failures: &'a Failures,
    pub insights: &'a Insights,
    pub release: Option<&'a ReleaseView>,
    pub lab: BTreeMap<String, Value>,
    /// Where the A/A comparisons came from, and how many each gave.
    pub aa_sources: Vec<(String, u64)>,
    /// The candidates of the calibration executions read, attempt id to
    /// reading (`<lab>/readings.json`, as `harness-e2e evaluator --readings`
    /// takes them); an evaluator campaign carries its own.
    pub readings: BTreeMap<String, evaluator_check::Reading>,
}

/// Adds the A/A comparisons of every file in `dir` (`harness-e2e insights
/// --json`, or its `calibration` alone) to the Console's own, once each, and
/// reads both kinds again over all of them. Returns each source with the
/// comparisons it added, the Console's own first.
pub(super) fn with_aa_files(own: &mut Calibration, dir: &Path) -> Vec<(String, u64)> {
    let key = |c: &AaComparison| (c.kind.clone(), c.a.clone(), c.b.clone());
    let mut seen = own
        .comparisons
        .iter()
        .map(key)
        .collect::<std::collections::BTreeSet<_>>();
    let mut sources = vec![(
        "this Console's executions".to_owned(),
        own.comparisons.len() as u64,
    )];
    let mut paths = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect::<Vec<_>>();
    paths.sort();
    for path in paths {
        let Some(read) = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            continue;
        };
        let comparisons = if read["calibration"].is_object() {
            &read["calibration"]["comparisons"]
        } else {
            &read["comparisons"]
        };
        let Ok(comparisons) = serde_json::from_value::<Vec<AaComparison>>(comparisons.clone())
        else {
            continue;
        };
        let added = comparisons
            .into_iter()
            .filter(|c| seen.insert(key(c)))
            .collect::<Vec<_>>();
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        sources.push((name, added.len() as u64));
        own.comparisons.extend(added);
    }
    if own.target == 0.0 {
        own.target = calibration::TARGET;
    }
    own.independent =
        calibration::summary(own.comparisons.iter().filter(|c| c.kind == "independent"));
    own.split = calibration::summary(own.comparisons.iter().filter(|c| c.kind == "split"));
    sources.retain(|(_, n)| *n > 0);
    sources
}

/// The newest summary of each kind in `dir`; a file that is not one is
/// skipped.
pub(super) fn lab_summaries(dir: &Path) -> BTreeMap<String, Value> {
    let mut newest = BTreeMap::<String, Value>::new();
    for path in std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
    {
        let Some(summary) = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            continue;
        };
        let Some(kind) = summary["kind"].as_str().map(str::to_owned) else {
            continue;
        };
        let at = |value: &Value| {
            value["generated_at"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        };
        if newest.get(&kind).is_none_or(|kept| at(&summary) > at(kept)) {
            newest.insert(kind, summary);
        }
    }
    newest
}

/// A lab rate (`{detected|caught, of}`) and what it rests on.
fn lab_rate(lab: &BTreeMap<String, Value>, kind: &str, key: &str) -> Option<(Rate, String)> {
    let summary = lab.get(kind)?;
    // The lab writes `Rate` as `{k, n, rate, low, high}`.
    let read = &summary["summary"][key];
    let rate = Rate::new(read["k"].as_u64()?, read["n"].as_u64()?);
    let model = &summary["model"];
    let model = match (model["provider"].as_str(), model["model"].as_str()) {
        (Some(provider), Some(name)) => format!("{provider}/{name}"),
        _ => model.as_str().unwrap_or("its model").to_owned(),
    };
    Some((
        rate,
        format!(
            "{} of {} entries decided, {model} with {} runs per arm, {}",
            rate.n,
            summary["entries"].as_array().map_or(0, Vec::len),
            summary["runs_per_arm"].as_u64().unwrap_or_default(),
            summary["generated_at"]
                .as_str()
                .and_then(|at| at.get(..10))
                .unwrap_or_default()
        ),
    ))
    .filter(|(rate, _)| rate.n > 0)
}

pub(super) fn health(inputs: Inputs<'_>) -> Health {
    let lab = &inputs.documents[..inputs.lab_documents.min(inputs.documents.len())];
    let (mut counted, mut complete, mut runs, mut benchmark_lost) = (0, 0, 0, 0);
    for run in lab
        .iter()
        .flat_map(|document| document["scenarios"].as_array().into_iter().flatten())
        .flat_map(|scenario| scenario["runs"].as_array().into_iter().flatten())
    {
        let cause = run["cause"].as_str().unwrap_or_default();
        if cause == "operator_cancelled" {
            continue;
        }
        runs += 1;
        if benchmark_failure(cause) {
            benchmark_lost += 1;
        }
        if run["technical"] == "valid" {
            counted += 1;
            if evidence_complete(run) {
                complete += 1;
            }
        }
    }

    // An evaluator campaign, read and its candidates read, wins over the
    // calibration executions this Console holds.
    let mut lab_summaries = inputs.lab;
    let campaign = lab_summaries.remove("evaluator").and_then(|summary| {
        let at = summary["generated_at"]
            .as_str()
            .and_then(|at| at.get(..10))
            .map(str::to_owned);
        serde_json::from_value::<EvaluatorCheck>(summary)
            .ok()
            .map(|check| (check, at))
    });
    let campaign_read = campaign.is_some();
    let (evaluator, evaluator_source) = match campaign {
        Some((check, at)) => {
            let runs = check.roles.iter().map(|role| role.runs).sum::<u64>();
            (
                Some(check),
                Some(format!(
                    "the evaluator campaign of {}, {runs} runs",
                    at.as_deref().unwrap_or("an unknown date")
                )),
            )
        }
        None if !inputs.calibration.is_empty() => {
            let mut check = evaluator_check::check(inputs.documents, &BTreeMap::new());
            evaluator_check::confirm(&mut check, &inputs.readings);
            (
                Some(check),
                Some("this Console's calibration executions and the labs' runs".to_owned()),
            )
        }
        None => (None, None),
    };
    let calibrated = evaluator
        .as_ref()
        .filter(|check| check.confirmed.false_success.n > 0);

    let p0 = inputs.release.map(|release| {
        let side = &release.current_side;
        Rate::new(side.p0_violations as u64, side.p0_runs_checked as u64)
    });

    // A/A, both kinds together: a false alarm is a false alarm whichever
    // pair raised it.
    let aa = inputs
        .insights
        .calibration
        .as_ref()
        .map(|aa| {
            let (independent, split) = (&aa.independent, &aa.split);
            (
                Rate::new(
                    independent.false_alarm_rate.k + split.false_alarm_rate.k,
                    independent.false_alarm_rate.n + split.false_alarm_rate.n,
                ),
                format!(
                    "{} independent and {} split A/A comparisons through the calibrated verdict: {}",
                    independent.comparisons,
                    split.comparisons,
                    inputs
                        .aa_sources
                        .iter()
                        .map(|(source, n)| format!("{n} from {source}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
        })
        .filter(|(rate, _)| rate.n > 0);
    let front = |what: &str| format!("not measured yet: {what}");
    let indicators = vec![
        indicator(
            "historical_critical",
            "Critical historical regressions detected",
            at_least(1.0),
            lab_rate(&lab_summaries, "historical_regressions", "critical").map(|(rate, _)| rate),
            lab_rate(&lab_summaries, "historical_regressions", "critical").map_or_else(
                || front("the historical regression suite replays real Harness bugs"),
                |(_, basis)| basis,
            ),
        ),
        indicator(
            "historical_other",
            "Other historical regressions detected",
            at_least(0.95),
            lab_rate(&lab_summaries, "historical_regressions", "non_critical")
                .map(|(rate, _)| rate),
            lab_rate(&lab_summaries, "historical_regressions", "non_critical").map_or_else(
                || front("the historical regression suite replays real Harness bugs"),
                |(_, basis)| basis,
            ),
        ),
        indicator(
            "mutation_critical",
            "Critical mutations detected",
            at_least(1.0),
            lab_rate(&lab_summaries, "mutations", "critical").map(|(rate, _)| rate),
            lab_rate(&lab_summaries, "mutations", "critical").map_or_else(
                || front("the mutation campaign plants controlled defects"),
                |(_, basis)| basis,
            ),
        ),
        indicator(
            "mutation_relevant",
            "Relevant mutations detected",
            at_least(0.90),
            lab_rate(&lab_summaries, "mutations", "mutation_detection_rate").map(|(rate, _)| rate),
            lab_rate(&lab_summaries, "mutations", "mutation_detection_rate").map_or_else(
                || front("the mutation campaign plants controlled defects"),
                |(_, basis)| basis,
            ),
        ),
        indicator(
            "aa_false_alarms",
            "False alarms in A/A",
            at_most(0.05),
            aa.as_ref().map(|(rate, _)| *rate),
            match aa {
                Some((_, basis)) => basis,
                None => front("A/A compares one configuration with itself"),
            },
        ),
        indicator(
            "evaluator_false_success",
            "Evaluator false success",
            at_most(0.01),
            calibrated.map(|check| check.confirmed.false_success),
            match calibrated {
                Some(check) => {
                    let c = &check.confirmed;
                    format!(
                        "wrong deliveries the evaluator completed, of the runs where an agent of known quality played its role ({}); {} candidates: {} confirmed, {} cleared by reading, {} not read yet and counted",
                        evaluator_source.as_deref().unwrap_or_default(),
                        c.candidates,
                        c.confirmed,
                        c.cleared,
                        c.unread
                    )
                }
                None => {
                    "not measured yet: run a suite with the agents of known quality (config/agents)"
                        .into()
                }
            },
        ),
        indicator(
            "human_agreement",
            "Agreement with independent human review",
            at_least(0.95),
            None,
            "not measured yet: no human labels".into(),
        ),
        indicator(
            "evidence_complete",
            "Complete evidence for decisions",
            at_least(1.0),
            Some(Rate::new(complete, counted)),
            "counted runs with their criteria, a reason for each one lost, and the transcript"
                .into(),
        ),
        indicator(
            "p0_violations",
            "Confirmed P0 violations",
            at_most(0.0),
            p0,
            "runs of the latest release that checked a P0 guarantee".into(),
        ),
        indicator(
            "infrastructure",
            "Infrastructure reliability",
            None,
            Some(Rate::new(runs - benchmark_lost, runs)),
            "runs not lost to the E2E's runner, the test's environment or the evaluation's".into(),
        ),
        match &inputs.insights.attribution.validation {
            Some(validation) => indicator(
                "attribution",
                "Failure attribution accuracy",
                None,
                Some(validation.accuracy),
                format!(
                    "failures of known component ({}) attributed to it",
                    validation.source
                ),
            ),
            None => indicator(
                "attribution",
                "Failure attribution accuracy",
                None,
                None,
                front("no failure of known component in these executions"),
            ),
        },
    ];

    let mut investigating = Vec::new();
    for test in &inputs.failures.tests {
        let counted = test.runs - test.not_counted;
        if test.incomplete > 0 && test.incomplete < counted {
            investigating.push(Investigation {
                test: test.test.clone(),
                concern: Concern::MixedOutcomes,
                detail: format!(
                    "{} of {counted} counted runs completed",
                    counted - test.incomplete
                ),
                execution: test
                    .example
                    .as_ref()
                    .map(|example| example.execution.clone()),
            });
        }
    }
    if let Some(check) = &evaluator {
        let mut disagreements = BTreeMap::<&str, Vec<&str>>::new();
        for suspect in check
            .gates_against_points
            .iter()
            .chain(&check.suspects)
            .chain(&check.evaluators_disagree)
        {
            disagreements
                .entry(&suspect.scenario)
                .or_default()
                .push(&suspect.why);
        }
        for (test, whys) in disagreements {
            investigating.push(Investigation {
                test: test.to_owned(),
                concern: Concern::EvaluatorDisagreement,
                detail: whys[0].to_owned()
                    + &if whys.len() > 1 {
                        format!(" (+{} more)", whys.len() - 1)
                    } else {
                        String::new()
                    },
                execution: None,
            });
        }
    }
    for (test, group) in &inputs.insights.scenarios {
        let n = group.efficiency.success.n;
        if n < FEW_RUNS {
            investigating.push(Investigation {
                test: test.clone(),
                concern: Concern::FewRuns,
                detail: format!("{n} counted {}", if n == 1 { "run" } else { "runs" }),
                execution: None,
            });
        }
    }
    investigating.sort_by(|a, b| a.concern.cmp(&b.concern).then(a.test.cmp(&b.test)));

    // What no run of the latest release checks: a guarantee none of its
    // combinations' runs checked, a capability none ran.
    let mut blind_spots = Vec::new();
    if let Some(release) = inputs.release {
        let reports = release
            .combinations
            .iter()
            .map(|combination| &combination.report)
            .collect::<Vec<_>>();
        if let Some(first) = reports.first() {
            for guarantee in &first.guarantees {
                let checked = reports.iter().any(|report| {
                    report
                        .guarantees
                        .iter()
                        .any(|other| other.id == guarantee.id && other.runs_checked > 0)
                });
                if !checked {
                    blind_spots.push(BlindSpot {
                        kind: "guarantee",
                        title: guarantee.title.clone(),
                    });
                }
            }
            for capability in &first.capabilities {
                let ran = reports.iter().any(|report| {
                    report
                        .capabilities
                        .iter()
                        .any(|other| other.id == capability.id && other.current.n > 0)
                });
                if !ran {
                    blind_spots.push(BlindSpot {
                        kind: "capability",
                        title: capability.title.clone(),
                    });
                }
            }
        }
    }

    Health {
        indicators,
        lab: lab_summaries,
        calibration: inputs.calibration,
        evaluator_campaign: evaluator_source.filter(|_| campaign_read),
        evaluator,
        investigating,
        blind_spots,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_target_is_met_only_when_the_interval_clears_it() {
        // 0 of 10: the point says 0%, the interval reaches 27.8%.
        assert_eq!(standing(at_most(0.01), &Rate::new(0, 10)), Standing::TooFew);
        assert_eq!(standing(at_most(0.01), &Rate::new(0, 1000)), Standing::Met);
        assert_eq!(
            standing(at_most(0.05), &Rate::new(30, 100)),
            Standing::Missed
        );
        assert_eq!(
            standing(at_least(0.95), &Rate::new(50, 50)),
            Standing::TooFew
        );
        assert_eq!(standing(at_least(1.0), &Rate::new(9, 10)), Standing::Missed);
        assert_eq!(standing(at_least(1.0), &Rate::new(10, 10)), Standing::Met);
        assert_eq!(standing(at_most(0.0), &Rate::new(0, 4)), Standing::Met);
        assert_eq!(standing(None, &Rate::new(3, 4)), Standing::NoTarget);
    }

    #[test]
    fn evidence_needs_criteria_a_reason_for_each_lost_one_and_the_transcript() {
        let run = |criteria: Value, transcript: Value| json!({"criteria": criteria, "transcript": transcript});
        let lost = json!([{"possible": 10, "awarded": 0, "reason": "missing record"}]);
        let silent = json!([{"possible": 10, "awarded": 0, "reason": ""}]);
        let transcript = json!([{"role": "user"}]);
        assert!(evidence_complete(&run(lost.clone(), transcript.clone())));
        assert!(!evidence_complete(&run(silent, transcript.clone())));
        assert!(!evidence_complete(&run(lost, json!([]))));
        assert!(!evidence_complete(&run(json!([]), transcript)));
    }

    #[test]
    fn the_newest_lab_summary_of_each_kind_feeds_its_targets() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, value: Value| {
            std::fs::write(dir.path().join(name), value.to_string()).unwrap();
        };
        let historical = |at: &str, detected: u64| {
            json!({
                "kind": "historical_regressions",
                "generated_at": at,
                "runs_per_arm": 3,
                "model": {"provider": "deepseek", "model": "deepseek-flash"},
                "summary": {"critical": {"k": detected, "n": 4}},
                "entries": [{"id": "a"}, {"id": "b"}, {"id": "c"}, {"id": "d"}, {"id": "e"}],
            })
        };
        write("old.json", historical("2026-12-16T00:00:00Z", 1));
        write("new.json", historical("2026-12-17T00:00:00Z", 4));
        write("notes.txt", json!({"kind": "historical_regressions"}));
        write("other.json", json!({"no": "kind"}));
        let lab = lab_summaries(dir.path());
        assert_eq!(lab.len(), 1);
        let (rate, basis) = lab_rate(&lab, "historical_regressions", "critical").unwrap();
        assert_eq!((rate.k, rate.n), (4, 4));
        assert!(
            basis.starts_with("4 of 5 entries decided, deepseek/deepseek-flash"),
            "{basis}"
        );
        assert!(lab_rate(&lab, "mutations", "critical").is_none());
        assert!(lab_summaries(&dir.path().join("missing")).is_empty());
    }
    #[test]
    fn the_a_a_counts_every_comparison_once_whatever_read_it() {
        let comparison = |kind: &str, a: &str, alarm: Option<&str>| {
            json!({"kind": kind, "subject": "m", "a": a, "b": format!("{a}'"),
                "runs_a": 10, "runs_b": 10, "verdict": "no_difference", "alarm": alarm,
                "reasons": [], "release": "ship", "release_findings": []})
        };
        let mut own = Calibration {
            comparisons: vec![serde_json::from_value(comparison("split", "x", None)).unwrap()],
            ..Calibration::default()
        };
        let dir = tempfile::tempdir().unwrap();
        // Release Control's, as `insights --json` writes it: one the Console
        // already read, one new.
        std::fs::write(
            dir.path().join("rc.json"),
            json!({"calibration": {"comparisons": [
                comparison("split", "x", None),
                comparison("independent", "y", Some("false_regression")),
            ]}})
            .to_string(),
        )
        .unwrap();
        // A campaign's calibration alone.
        std::fs::write(
            dir.path().join("campaign.json"),
            json!({"comparisons": [comparison("split", "z", None)]}).to_string(),
        )
        .unwrap();
        std::fs::write(dir.path().join("broken.json"), "{").unwrap();
        let sources = with_aa_files(&mut own, dir.path());
        assert_eq!(
            sources,
            [
                ("this Console's executions".to_owned(), 1),
                ("campaign.json".to_owned(), 1),
                ("rc.json".to_owned(), 1),
            ]
        );
        assert_eq!(own.comparisons.len(), 3);
        assert_eq!(own.split.comparisons, 2);
        assert_eq!(
            (
                own.independent.false_alarm_rate.k,
                own.independent.false_alarm_rate.n
            ),
            (1, 1)
        );
    }
}
