//! Benchmark Health: can we trust the instrument? Answer 2's initial targets,
//! each with what it was read over, its 95% interval and whether that
//! interval clears the target; the evaluator's calibration against agents of
//! known quality; the tests under investigation and what no run checks.
use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use super::intelligence::{Failures, ReadExecution, ReleaseView};
use crate::evaluator_check::{self, EvaluatorCheck};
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
    /// The executions of agents of known quality read, newest first.
    pub calibration: Vec<ReadExecution>,
    /// The evaluator's check over them and the labs' runs; none without a
    /// calibration execution.
    pub evaluator: Option<EvaluatorCheck>,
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

    let evaluator = (!inputs.calibration.is_empty())
        .then(|| evaluator_check::check(inputs.documents, &BTreeMap::new()));
    let calibrated = evaluator.as_ref().filter(|check| check.false_success.n > 0);

    let p0 = inputs.release.map(|release| {
        let side = &release.current_side;
        Rate::new(side.p0_violations as u64, side.p0_runs_checked as u64)
    });

    let front = |what: &str| format!("not measured yet: {what}");
    let indicators =
        vec![
        indicator(
            "historical_critical",
            "Critical historical regressions detected",
            at_least(1.0),
            None,
            front("the historical regression suite replays real Harness bugs"),
        ),
        indicator(
            "historical_other",
            "Other historical regressions detected",
            at_least(0.95),
            None,
            front("the historical regression suite replays real Harness bugs"),
        ),
        indicator(
            "mutation_critical",
            "Critical mutations detected",
            at_least(1.0),
            None,
            front("the mutation campaign plants controlled defects"),
        ),
        indicator(
            "mutation_relevant",
            "Relevant mutations detected",
            at_least(0.90),
            None,
            front("the mutation campaign plants controlled defects"),
        ),
        indicator(
            "aa_false_alarms",
            "False alarms in A/A",
            at_most(0.05),
            None,
            front("A/A runs identical versions independently"),
        ),
        indicator(
            "evaluator_false_success",
            "Evaluator false success",
            at_most(0.01),
            calibrated.map(|check| check.false_success),
            match calibrated {
                Some(check) => format!(
                    "runs of agents wrong by construction the evaluator completed; {} {}",
                    check.holes.len(),
                    if check.holes.len() == 1 { "hole" } else { "holes" }
                ),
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
            "runs not lost to the E2E's runner, the test's environment or the evaluation's"
                .into(),
        ),
        indicator(
            "attribution",
            "Failure attribution accuracy",
            None,
            None,
            front("failure attribution against labelled failures"),
        ),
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
        for suspect in check.gates_against_points.iter().chain(&check.suspects) {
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
        calibration: inputs.calibration,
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
}
