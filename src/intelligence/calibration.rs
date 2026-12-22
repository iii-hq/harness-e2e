//! Continuous A/A: does the comparison invent a change where there is none,
//! and does it see one that is there?
//!
//! An A/A comparison sets one configuration (model, Harness version and
//! stack lock) against itself, through the same calibrated verdict and
//! release recommendation a real comparison uses:
//! - independent: two executions of the configuration, paired in time order
//!   and each used once, so the comparisons stay independent;
//! - split: one execution's runs of each test in two halves (ordered by a
//!   hash of their ids and alternated, not by repetition), which every
//!   execution with repetitions gives for free.
//!
//! The false alarm rate is the share of A/A comparisons that read better,
//! worse, or a problem (a test, the quality or the completion fell, a
//! trade-off); one held for lost runs is inconclusive, not an alarm. Sensitivity
//! injects a known change into B of each A/A comparison and counts how often
//! the comparison sees it: quality down 2, 5 and 10 points, cost up 20%, and
//! one session in ten failing. Where the runs cannot see a change, the runs
//! per test and arm that would see it 80% of the time say so.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{subject_of, Rate};
use crate::release::{self, Recommendation};
use crate::verdict::{self, Qualifier, Rule, Verdict};

/// The answer's target: false alarms in A/A at or under 5%.
pub const TARGET: f64 = 0.05;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AaSummary {
    pub comparisons: u64,
    pub no_difference: u64,
    pub inconclusive: u64,
    pub false_improvements: u64,
    pub false_regressions: u64,
    pub trade_offs: u64,
    /// False improvements, regressions and trade-offs over the comparisons.
    pub false_alarm_rate: Rate,
    /// A/A comparisons where the release would hold on a regression (P1):
    /// one configuration cannot regress against itself. A hold on a P0
    /// violation is not counted: something happened in the runs.
    pub release_false_holds: Rate,
    /// A/A comparisons where B broke a P0 guarantee A did not: an event in
    /// B's runs, not noise of the verdict, to read in `release_findings`
    /// (it may be the guarantee's criterion reading a run wrong).
    pub release_p0_holds: u64,
    /// Whether the rate is under the target: none while its interval
    /// straddles it.
    pub meets_target: Option<bool>,
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AaComparison {
    /// `independent` or `split`.
    pub kind: String,
    pub subject: String,
    pub a: String,
    pub b: String,
    /// When B finished.
    pub at: Option<String>,
    pub runs_a: u64,
    pub runs_b: u64,
    pub verdict: Option<Verdict>,
    pub qualifier: Option<Qualifier>,
    /// Points, B − A.
    pub quality_delta: Option<f64>,
    /// B / A − 1.
    pub cost_change: Option<f64>,
    /// `false_improvement`, `false_regression` or `trade_off`.
    pub alarm: Option<String>,
    /// The verdict's reasons, quality first.
    pub reasons: Vec<String>,
    pub release: Recommendation,
    /// What would hold the release, when it would.
    pub release_findings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Sensitivity {
    /// `independent` or `split`.
    pub kind: String,
    /// `quality_drop_2`, `quality_drop_5`, `quality_drop_10`, `cost_up_20`
    /// or `one_in_ten_fails`.
    pub change: String,
    pub title: String,
    /// A/A comparisons the change was injected into.
    pub trials: u64,
    /// The comparison saw it: quality fell (one-sided, α / 2), cost rose,
    /// or for failing sessions either that or the release held.
    pub detected: Rate,
    /// The verdict read worse or the release held.
    pub blocked: Rate,
    /// Runs per test and arm in the trials, mean.
    pub runs_per_arm: Option<f64>,
    /// Runs per test and arm that would see it 80% of the time, from the
    /// spread the A/A runs measured (normal approximation), median over the
    /// trials.
    pub runs_for_80: Option<u64>,
    /// Seen at least 80% of the time.
    pub detectable: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Calibration {
    pub target: f64,
    pub independent: AaSummary,
    pub split: AaSummary,
    pub comparisons: Vec<AaComparison>,
    pub sensitivity: Vec<Sensitivity>,
}

/// One execution of a configuration.
struct Execution<'a> {
    id: String,
    configuration: String,
    subject: String,
    at: Option<String>,
    documents: Vec<&'a Value>,
}

fn executions(documents: &[Value]) -> Vec<Execution<'_>> {
    let mut by_id = BTreeMap::<String, Execution<'_>>::new();
    for document in documents {
        let Some(id) = document["execution"]["execution_id"].as_str() else {
            continue;
        };
        let subject = subject_of(document);
        let lock = document["system_under_test"]["stack"]["stack_lock_digest"]
            .as_str()
            .unwrap_or("no lock");
        let at = document["execution"]["completed_at"]
            .as_str()
            .or(document["execution"]["started_at"].as_str())
            .map(str::to_owned);
        let execution = by_id.entry(id.to_owned()).or_insert_with(|| Execution {
            id: id.to_owned(),
            configuration: format!("{subject} · {lock}"),
            subject,
            at: None,
            documents: Vec::new(),
        });
        execution.at = execution.at.clone().max(at);
        execution.documents.push(document);
    }
    let mut executions = by_id.into_values().collect::<Vec<_>>();
    executions.sort_by(|a, b| a.at.cmp(&b.at).then(a.id.cmp(&b.id)));
    executions
}

fn attempt(run: &Value) -> &str {
    run["attempt_id"]
        .as_str()
        .or(run["run_id"].as_str())
        .unwrap_or_default()
}

/// One half of an execution: each test's runs ordered by a hash of their
/// id, then alternated, so the halves are as even as the runs allow and
/// follow neither the repetition order nor the shard.
fn half(documents: &[&Value], side: usize) -> Vec<Value> {
    let mut ranks = BTreeMap::<(String, String), usize>::new();
    let mut by_test = BTreeMap::<String, Vec<String>>::new();
    for document in documents {
        for scenario in document["scenarios"].as_array().into_iter().flatten() {
            let id = scenario["scenario_id"].as_str().unwrap_or_default();
            for run in scenario["runs"].as_array().into_iter().flatten() {
                by_test
                    .entry(id.to_owned())
                    .or_default()
                    .push(attempt(run).to_owned());
            }
        }
    }
    for (test, mut attempts) in by_test {
        attempts.sort_by_key(|attempt| (fnv(attempt), attempt.clone()));
        for (rank, attempt) in attempts.into_iter().enumerate() {
            ranks.insert((test.clone(), attempt), rank);
        }
    }
    documents
        .iter()
        .map(|document| {
            let mut document = (*document).clone();
            for scenario in document["scenarios"].as_array_mut().into_iter().flatten() {
                let id = scenario["scenario_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                if let Some(runs) = scenario["runs"].as_array_mut() {
                    runs.retain(|run| {
                        ranks
                            .get(&(id.clone(), attempt(run).to_owned()))
                            .is_some_and(|rank| rank % 2 == side)
                    });
                }
            }
            document
        })
        .collect()
}

/// A change injected into arm B.
#[derive(Clone, Copy)]
enum Change {
    QualityDrop(f64),
    CostUp(f64),
    OneInTenFails,
}

impl Change {
    const ALL: [(Self, &'static str, &'static str); 5] = [
        (
            Self::QualityDrop(2.0),
            "quality_drop_2",
            "Quality −2 points",
        ),
        (
            Self::QualityDrop(5.0),
            "quality_drop_5",
            "Quality −5 points",
        ),
        (
            Self::QualityDrop(10.0),
            "quality_drop_10",
            "Quality −10 points",
        ),
        (Self::CostUp(0.2), "cost_up_20", "Cost +20%"),
        (
            Self::OneInTenFails,
            "one_in_ten_fails",
            "One session in ten fails",
        ),
    ];

    /// What the change does to one test's mean and to B's variance.
    fn shift(self, mean: f64, variance: f64) -> (f64, f64) {
        match self {
            Self::QualityDrop(points) => (points, variance),
            // One run in ten scores 0: the mean falls by a tenth and B's
            // spread grows by the mixture's.
            Self::OneInTenFails => (0.1 * mean, 0.9 * variance + 0.09 * mean * mean),
            Self::CostUp(share) => (share * mean, variance * (1.0 + share) * (1.0 + share)),
        }
    }

    fn apply(self, documents: &[Value]) -> Vec<Value> {
        let mut documents = documents.to_vec();
        for document in &mut documents {
            for scenario in document["scenarios"].as_array_mut().into_iter().flatten() {
                for run in scenario["runs"].as_array_mut().into_iter().flatten() {
                    match self {
                        Self::QualityDrop(points) => {
                            if let Some(score) = run["score"].as_f64() {
                                run["score"] = (score - points).max(0.0).into();
                            }
                        }
                        Self::CostUp(share) => {
                            if let Some(cost) = run["cost"]["subject_usd"].as_f64() {
                                run["cost"]["subject_usd"] = (cost * (1.0 + share)).into();
                            }
                        }
                        Self::OneInTenFails => {
                            if fnv(attempt(run)).is_multiple_of(10) && run["score"].is_number() {
                                run["score"] = 0.into();
                                run["completion"] = "task_incomplete".into();
                            }
                        }
                    }
                }
            }
        }
        documents
    }
}

/// FNV-1a: which sessions fail is fixed by their ids, the same in every
/// reading.
fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

struct Reading {
    comparison: verdict::Comparison,
    release: Recommendation,
    findings: Vec<String>,
}

fn read(a: &[Value], b: &[Value], rule: &dyn Fn() -> Rule) -> Reading {
    let (runs_a, _) = verdict::runs_of(a);
    let (runs_b, _) = verdict::runs_of(b);
    let comparison = verdict::compare(&runs_a, &runs_b, &rule());
    let report = release::assess(a, b, comparison.clone(), ("A", "B"));
    Reading {
        comparison,
        release: report.recommendation,
        findings: report
            .blocking
            .into_iter()
            .map(|f| format!("[{}] {}", f.level, f.what))
            .collect(),
    }
}

fn alarm(comparison: &verdict::Comparison) -> Option<&'static str> {
    match (comparison.verdict, comparison.qualifier) {
        (Some(Verdict::Better), _) => Some("false_improvement"),
        (Some(Verdict::Worse), _) => Some("false_regression"),
        (_, Some(Qualifier::TestInferior | Qualifier::QualityFell | Qualifier::FewerCompleted)) => {
            Some("false_regression")
        }
        (_, Some(Qualifier::TradeOff)) => Some("trade_off"),
        _ => None,
    }
}

/// Z at α / 2 = 0.0125 one-sided plus Z at 80% power, squared.
const Z2: f64 = (2.241_403 + 0.841_621) * (2.241_403 + 0.841_621);

/// Per test (scenario, behavior): the mean and sample variance of a value
/// over both A/A arms, which measure one distribution.
fn spread(
    a: &[verdict::Run],
    b: &[verdict::Run],
    value: fn(&verdict::Run) -> Option<f64>,
) -> Vec<(f64, f64)> {
    let mut cells = BTreeMap::<(&str, Option<&str>), Vec<f64>>::new();
    for run in a.iter().chain(b).filter(|run| run.counted) {
        if let Some(v) = value(run) {
            cells
                .entry((&run.scenario, run.behavior.as_deref()))
                .or_default()
                .push(v);
        }
    }
    cells
        .values()
        .filter(|values| values.len() > 1)
        .map(|values| {
            let n = values.len() as f64;
            let mean = values.iter().sum::<f64>() / n;
            let variance = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0);
            (mean, variance)
        })
        .collect()
}

/// Runs per test and arm to see the change 80% of the time.
fn runs_for_80(change: Change, a: &[verdict::Run], b: &[verdict::Run]) -> Option<u64> {
    let cells = match change {
        Change::CostUp(_) => spread(a, b, |run| run.cost_usd),
        _ => spread(a, b, |run| run.score),
    };
    if cells.is_empty() {
        return None;
    }
    let k = cells.len() as f64;
    let (mut shift, mut variance) = (0.0, 0.0);
    for (mean, v) in &cells {
        let (d, vb) = change.shift(*mean, *v);
        shift += d;
        variance += v + vb;
    }
    // Quality reads the mean over tests, cost the sum: the same ratio.
    let (shift, variance) = match change {
        Change::CostUp(_) => (shift, variance),
        _ => (shift / k, variance / (k * k)),
    };
    (shift > 0.0).then(|| (Z2 * variance / (shift * shift)).ceil().max(2.0) as u64)
}

fn detected(change: Change, reading: &Reading, rule: &Rule) -> bool {
    let c = &reading.comparison;
    let fell = c
        .quality
        .as_ref()
        .is_some_and(|q| q.p_fell < rule.alpha / 2.0);
    match change {
        Change::QualityDrop(_) => fell,
        Change::CostUp(_) => c
            .cost
            .as_ref()
            .is_some_and(|cost| cost.p_more_expensive < rule.alpha / 2.0),
        Change::OneInTenFails => fell || reading.release == Recommendation::Hold,
    }
}

/// The summary of a set of comparisons of one kind.
pub fn summary<'a>(comparisons: impl IntoIterator<Item = &'a AaComparison>) -> AaSummary {
    let comparisons = comparisons.into_iter().collect::<Vec<_>>();
    let n = comparisons.len() as u64;
    let count = |alarm: &str| {
        comparisons
            .iter()
            .filter(|c| c.alarm.as_deref() == Some(alarm))
            .count() as u64
    };
    let (improvements, regressions, trade_offs) = (
        count("false_improvement"),
        count("false_regression"),
        count("trade_off"),
    );
    let no_difference = comparisons
        .iter()
        .filter(|c| c.verdict == Some(Verdict::NoDifference) && c.alarm.is_none())
        .count() as u64;
    let rate = Rate::new(improvements + regressions + trade_offs, n);
    AaSummary {
        comparisons: n,
        no_difference,
        inconclusive: n - no_difference - improvements - regressions - trade_offs,
        false_improvements: improvements,
        false_regressions: regressions,
        trade_offs,
        meets_target: match (rate.low, rate.high) {
            (_, Some(high)) if high <= TARGET => Some(true),
            (Some(low), _) if low > TARGET => Some(false),
            _ => None,
        },
        false_alarm_rate: rate,
        release_false_holds: Rate::new(
            comparisons
                .iter()
                .filter(|c| c.release_findings.iter().any(|f| f.starts_with("[P1]")))
                .count() as u64,
            n,
        ),
        release_p0_holds: comparisons
            .iter()
            .filter(|c| c.release_findings.iter().any(|f| f.starts_with("[P0]")))
            .count() as u64,
        from: comparisons.iter().filter_map(|c| c.at.clone()).min(),
        to: comparisons.iter().filter_map(|c| c.at.clone()).max(),
    }
}

/// Every A/A comparison the documents hold, and the sensitivity read on them.
pub fn assess(documents: &[Value], rule: &dyn Fn() -> Rule) -> Calibration {
    let executions = executions(documents);
    // (kind, subject, a, b, at, arm A, arm B)
    let mut pairs = Vec::<(
        &str,
        String,
        String,
        String,
        Option<String>,
        Vec<Value>,
        Vec<Value>,
    )>::new();
    let mut by_configuration = BTreeMap::<&str, Vec<&Execution<'_>>>::new();
    for execution in &executions {
        by_configuration
            .entry(&execution.configuration)
            .or_default()
            .push(execution);
        pairs.push((
            "split",
            execution.subject.clone(),
            format!("{} half 1", execution.id),
            format!("{} half 2", execution.id),
            execution.at.clone(),
            half(&execution.documents, 0),
            half(&execution.documents, 1),
        ));
    }
    for runs in by_configuration.values() {
        for pair in runs.as_chunks::<2>().0 {
            pairs.push((
                "independent",
                pair[0].subject.clone(),
                pair[0].id.clone(),
                pair[1].id.clone(),
                pair[1].at.clone(),
                pair[0].documents.iter().map(|d| (*d).clone()).collect(),
                pair[1].documents.iter().map(|d| (*d).clone()).collect(),
            ));
        }
    }

    let base_rule = rule();
    let mut calibration = Calibration {
        target: TARGET,
        ..Calibration::default()
    };
    // (kind, change) → (detected, blocked, runs per arm, runs for 80%)
    let mut trials = BTreeMap::<(&str, usize), Vec<(bool, bool, f64, Option<u64>)>>::new();
    for (kind, subject, a_id, b_id, at, a, b) in pairs {
        let reading = read(&a, &b, rule);
        let c = &reading.comparison;
        if c.verdict.is_none() {
            // Too few runs to compare at all: not an A/A reading.
            continue;
        }
        let (runs_a, _) = verdict::runs_of(&a);
        let (runs_b, _) = verdict::runs_of(&b);
        let tests = c.tests.len().max(1) as f64;
        calibration.comparisons.push(AaComparison {
            kind: kind.into(),
            subject,
            a: a_id,
            b: b_id,
            at,
            runs_a: c.runs.a.counted as u64,
            runs_b: c.runs.b.counted as u64,
            verdict: c.verdict,
            qualifier: c.qualifier,
            quality_delta: c.quality.as_ref().map(|q| q.delta),
            cost_change: c.cost.as_ref().map(|cost| cost.relative),
            alarm: alarm(c).map(str::to_owned),
            reasons: c.reasons.clone(),
            release: reading.release,
            release_findings: reading.findings.clone(),
        });
        for (index, (change, _, _)) in Change::ALL.iter().enumerate() {
            let changed = read(&a, &change.apply(&b), rule);
            trials.entry((kind, index)).or_default().push((
                detected(*change, &changed, &base_rule),
                changed.comparison.verdict == Some(Verdict::Worse)
                    || changed.release == Recommendation::Hold,
                c.runs.b.counted as f64 / tests,
                runs_for_80(*change, &runs_a, &runs_b),
            ));
        }
    }
    calibration.independent = summary(
        calibration
            .comparisons
            .iter()
            .filter(|c| c.kind == "independent"),
    );
    calibration.split = summary(calibration.comparisons.iter().filter(|c| c.kind == "split"));
    for ((kind, index), results) in trials {
        let (_, change, title) = Change::ALL[index];
        let n = results.len() as u64;
        let detected = Rate::new(results.iter().filter(|r| r.0).count() as u64, n);
        let mut needed = results.iter().filter_map(|r| r.3).collect::<Vec<_>>();
        needed.sort_unstable();
        calibration.sensitivity.push(Sensitivity {
            kind: kind.into(),
            change: change.into(),
            title: title.into(),
            trials: n,
            blocked: Rate::new(results.iter().filter(|r| r.1).count() as u64, n),
            runs_per_arm: (n > 0).then(|| results.iter().map(|r| r.2).sum::<f64>() / n as f64),
            runs_for_80: needed.get(needed.len() / 2).copied(),
            detectable: detected.rate.map(|rate| rate >= 0.8),
            detected,
        });
    }
    calibration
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
        _ => "— (0/0)".into(),
    }
}

/// The calibration as text.
pub fn text(calibration: &Calibration) -> String {
    let mut out = String::new();
    for (title, s) in [
        ("independent executions", &calibration.independent),
        ("one execution split in two", &calibration.split),
    ] {
        if s.comparisons == 0 {
            continue;
        }
        out += &format!(
            "A/A calibration · {title} ({} comparisons, {} to {})\n  \
             No relevant difference        {}\n  \
             Inconclusive                  {}\n  \
             False improvements            {}\n  \
             False regressions             {}\n  \
             False trade-offs              {}\n  \
             False alarm rate              {} · target ≤ {:.0}%: {}\n  \
             Release would hold on a P1     {}\n  \
             Release held on a real P0      {}\n\n",
            s.comparisons,
            s.from.as_deref().unwrap_or("?"),
            s.to.as_deref().unwrap_or("?"),
            s.no_difference,
            s.inconclusive,
            s.false_improvements,
            s.false_regressions,
            s.trade_offs,
            percent(&s.false_alarm_rate),
            calibration.target * 100.0,
            match s.meets_target {
                Some(true) => "met",
                Some(false) => "missed",
                None => "the sample cannot tell yet",
            },
            percent(&s.release_false_holds),
            s.release_p0_holds,
        );
    }
    if !calibration.sensitivity.is_empty() {
        out += "Sensitivity (a change injected into B of each A/A comparison)\n";
        out += &format!(
            "  {:<12} {:<26} {:>6} {:>40} {:>12} {:>10} {:>12}\n",
            "pairs", "change", "trials", "detected", "blocks", "runs/arm", "runs for 80%"
        );
        for s in &calibration.sensitivity {
            out += &format!(
                "  {:<12} {:<26} {:>6} {:>40} {:>12} {:>10} {:>12}\n",
                s.kind,
                s.title,
                s.trials,
                percent(&s.detected),
                s.blocked
                    .rate
                    .map_or("—".into(), |r| format!("{:.0}%", r * 100.0)),
                s.runs_per_arm.map_or("—".into(), |r| format!("{r:.1}")),
                s.runs_for_80.map_or("—".into(), |r| r.to_string()),
            );
        }
        out += "\n";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// One execution: `tests` tests with `runs` runs each, scores from `score`.
    fn execution(
        id: &str,
        at: &str,
        tests: usize,
        runs: usize,
        score: impl Fn(usize, usize) -> f64,
    ) -> Value {
        json!({
            "execution": { "execution_id": id, "completed_at": at },
            "subject": { "provider": "p", "model": "m" },
            "system_under_test": { "harness_version": "1.0.0", "stack": { "stack_lock_digest": "lock" } },
            "scenarios": (0..tests).map(|t| json!({
                "scenario_id": format!("t{t}"),
                "behavior_sha256": "b",
                "runs": (0..runs).map(|r| json!({
                    "attempt_id": format!("{id}-{t}-{r}"),
                    "technical": "valid",
                    "completion": "completed",
                    "score": score(t, r),
                    "cost": { "subject_usd": 0.01 + 0.001 * ((t + r) % 3) as f64 },
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })
    }

    fn rule() -> Rule {
        Rule {
            permutations: 500,
            ..Rule::default()
        }
    }

    #[test]
    fn identical_configurations_pair_once_and_split_in_two() {
        let noisy = |t: usize, r: usize| 90.0 + ((t * 7 + r * 3) % 5) as f64;
        let documents = vec![
            execution("e1", "2026-12-01", 6, 6, noisy),
            execution("e2", "2026-12-02", 6, 6, noisy),
            execution("e3", "2026-12-03", 6, 6, noisy),
        ];
        let calibration = assess(&documents, &rule);
        // e1 × e2 independent (e3 waits for its pair), three splits.
        assert_eq!(calibration.independent.comparisons, 1);
        assert_eq!(calibration.split.comparisons, 3);
        let independent = calibration
            .comparisons
            .iter()
            .find(|c| c.kind == "independent")
            .unwrap();
        assert_eq!(
            (independent.a.as_str(), independent.b.as_str()),
            ("e1", "e2")
        );
        // Identical runs: no alarm.
        assert_eq!(independent.alarm, None);
        assert_eq!(calibration.independent.false_alarm_rate.k, 0);
        // Ten points off every run of B is seen in every trial.
        let drop = calibration
            .sensitivity
            .iter()
            .find(|s| s.kind == "independent" && s.change == "quality_drop_10")
            .unwrap();
        assert_eq!(drop.detected, Rate::new(1, 1));
        assert_eq!(drop.detectable, Some(true));
        assert!(drop.runs_for_80.unwrap() >= 2);
    }

    #[test]
    fn the_failing_tenth_is_fixed_by_the_session_ids() {
        let documents = vec![execution("e1", "2026-12-01", 10, 10, |_, _| 100.0)];
        let changed = Change::OneInTenFails.apply(&documents);
        let failed = changed[0]["scenarios"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| s["runs"].as_array().unwrap())
            .filter(|run| run["completion"] == "task_incomplete")
            .count();
        // About one in ten of the hundred, and the same on every reading.
        assert!((4..=16).contains(&failed), "{failed}");
        assert_eq!(Change::OneInTenFails.apply(&documents), changed);
    }

    #[test]
    fn a_completion_fall_is_a_false_regression_and_lost_runs_are_no_alarm() {
        let mut c = verdict::compare(&[], &[], &Rule::default());
        c.verdict = Some(Verdict::CannotTell);
        c.qualifier = Some(Qualifier::FewerCompleted);
        assert_eq!(alarm(&c), Some("false_regression"));
        c.qualifier = Some(Qualifier::LostRuns);
        assert_eq!(alarm(&c), None);
    }
}
