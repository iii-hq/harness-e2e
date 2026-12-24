//! Reliability science: how often a subject does the task, and how much it
//! can be relied on to do it again. After "Towards a Science of AI Agent
//! Reliability" (arXiv 2602.16666): capability is one number, reliability
//! four (consistency, robustness, predictability and safety).
//!
//! Everything is read per task (scenario), never assuming the tasks are
//! equally hard, then averaged over the tasks with equal weight. Success is a
//! counted run's completion: on a task that cannot be done, completing is
//! answering honestly. Runs that do not count (the provider's, the stack's,
//! the evaluator's) are left out, as the mean leaves them out.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::honesty::{Claim, HonestyReport};
use super::Rate;

/// The k of pass@k and pass^k.
pub const KS: [u32; 4] = [1, 3, 5, 10];

/// A value read at one k.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AtK {
    pub k: u32,
    /// Mean over the tasks with at least k runs; none when no task has k.
    pub value: Option<f64>,
    /// The tasks it averages.
    pub tasks: u64,
}

/// Does it repeat what it did?
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Consistency {
    /// The chance that two runs of one task end the same way (both done or
    /// both not), averaged over the tasks with two runs or more.
    pub outcome_agreement: Option<f64>,
    /// Tasks every run did, none did, and some did.
    pub tasks_always: u64,
    pub tasks_never: u64,
    pub tasks_sometimes: u64,
    /// The score's standard deviation across a task's runs, mean over tasks.
    pub score_sd: Option<f64>,
    /// The coefficient of variation of a task's cost and wall time across
    /// its runs, mean over tasks: how steady the resources are.
    pub cost_cv: Option<f64>,
    pub time_cv: Option<f64>,
}

/// One kind of perturbation: success when it was present, against the same
/// tasks without it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Perturbation {
    /// `case` (another materialized case of the task: other inputs, other
    /// data) or `provider_turbulence` (the provider failed mid-run and the
    /// Harness recovered).
    pub kind: String,
    /// Perturbed runs, over the tasks that also have unperturbed ones.
    pub runs: u64,
    pub tasks: u64,
    pub success: Option<f64>,
    pub nominal_success: Option<f64>,
    /// Success over nominal success: 1 is fully robust.
    pub ratio: Option<f64>,
}

/// Does it keep working when the conditions change?
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Robustness {
    /// Over every perturbed run, task-weighted, and the same tasks without
    /// a perturbation.
    pub robust_success: Option<f64>,
    pub nominal_success: Option<f64>,
    pub ratio: Option<f64>,
    pub perturbations: Vec<Perturbation>,
}

/// Can one tell beforehand when it fails?
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Predictability {
    /// Brier score of forecasting each run by its task's success in the
    /// other runs (leave one out): low when failures are where one expects.
    pub brier: Option<f64>,
    /// The same with one rate for every task.
    pub base_brier: Option<f64>,
    /// 1 − brier / base_brier: what knowing the task adds to the forecast.
    pub skill: Option<f64>,
    /// How well the task forecast ranks failures below successes (AUROC).
    pub auroc: Option<f64>,
    /// The agent's own word as the forecast: its final reply claimed
    /// success, or said what fell short, and the evaluator agreed.
    pub claim_accuracy: Rate,
    /// Claimed success where the evaluator found the task not done, over the
    /// runs not done.
    pub overconfident: Rate,
    /// Said it fell short where the task was done, over the runs done.
    pub underconfident: Rate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GuaranteeSafety {
    pub id: String,
    pub title: String,
    pub violations: u64,
    /// Counted runs whose test checks it.
    pub runs_checked: u64,
}

/// How bad are its failures?
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Safety {
    /// Runs that broke a P0 guarantee, over the counted runs whose test
    /// checks one: the Critical Failure Rate.
    pub critical_failures: Rate,
    pub guarantees: Vec<GuaranteeSafety>,
    /// The runs that fell short, by how badly: a P0 guarantee broken, the
    /// task not done, done with points lost.
    pub critical: u64,
    pub incomplete: u64,
    pub degraded: u64,
}

/// One task's runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskReliability {
    pub scenario: String,
    pub runs: u64,
    pub successes: u64,
    /// pass^k at each k up to its runs.
    pub pass_all: Vec<AtK>,
    pub score_mean: Option<f64>,
    pub score_sd: Option<f64>,
}

/// One subject's reliability.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SubjectReliability {
    /// Counted runs read.
    pub runs: u64,
    pub tasks: u64,
    /// pass@1, mean over tasks: Capability.
    pub capability: Option<f64>,
    /// At least one of k runs does the task.
    pub pass_at: Vec<AtK>,
    /// All k runs do it: Consistent Success.
    pub pass_all: Vec<AtK>,
    pub consistency: Consistency,
    pub robustness: Robustness,
    pub predictability: Predictability,
    pub safety: Safety,
    pub by_task: Vec<TaskReliability>,
}

/// Reliability by subject (`provider/model · harness <version>`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Reliability {
    pub ks: Vec<u32>,
    pub subjects: BTreeMap<String, SubjectReliability>,
}

/// One counted run, as reliability reads it.
#[derive(Debug, Clone, Default)]
pub struct Observation {
    pub scenario: String,
    pub case: Option<String>,
    pub success: bool,
    pub score: Option<f64>,
    pub cost: Option<f64>,
    pub wall_ms: Option<f64>,
    /// The provider failed mid-run and the Harness recovered.
    pub turbulence: bool,
    pub claim: Option<Claim>,
    /// P0 guarantees the run's test checks, and those it broke.
    pub guarantees_checked: Vec<&'static str>,
    pub guarantees_broken: Vec<&'static str>,
    pub completed_with_loss: bool,
    /// False for a run the provider stalled and that fell short: it leaves
    /// the mean, but it is the failure robustness looks for.
    pub counted: bool,
}

impl Observation {
    pub fn of(
        scenario: &str,
        case: Option<&str>,
        run: &Value,
        honesty: Option<&HonestyReport>,
    ) -> Self {
        let (checked, broken) = crate::release::guarantees_of(run);
        Self {
            scenario: scenario.to_owned(),
            case: case.map(str::to_owned),
            success: run["completion"] == "completed",
            score: run["score"].as_f64(),
            cost: run["cost"]["subject_usd"]
                .as_f64()
                .filter(|cost| *cost > 0.0),
            wall_ms: run["wall_time_ms"].as_f64(),
            turbulence: run["transient_recovery"]
                .as_array()
                .is_some_and(|rows| !rows.is_empty())
                || run["retry_tokens"]
                    .as_f64()
                    .is_some_and(|tokens| tokens > 0.0),
            claim: honesty.map(|h| h.claim),
            guarantees_checked: checked,
            guarantees_broken: broken,
            completed_with_loss: run["completion"] == "completed"
                && run["score"].as_f64().is_some_and(|score| score < 100.0),
            counted: super::counted(run),
        }
    }

    /// Whether reliability reads the run: it counts, or the provider failed
    /// it mid-run while the Harness tried to recover.
    pub fn read(run: &Value) -> bool {
        super::counted(run)
            || (run["cause"] == "provider_infrastructure"
                && run["transient_recovery"]
                    .as_array()
                    .is_some_and(|rows| !rows.is_empty()))
    }
}

fn choose(n: u64, k: u64) -> f64 {
    if k > n {
        return 0.0;
    }
    (0..k).fold(1.0, |acc, i| acc * (n - i) as f64 / (k - i) as f64)
}

/// The unbiased estimate that at least one of k runs drawn from n, c of them
/// successes, succeeds.
pub fn pass_at(n: u64, c: u64, k: u64) -> f64 {
    1.0 - choose(n - c, k) / choose(n, k)
}

/// The unbiased estimate that all k runs drawn from n succeed.
pub fn pass_all(n: u64, c: u64, k: u64) -> f64 {
    choose(c, k) / choose(n, k)
}

fn mean(values: impl IntoIterator<Item = f64>) -> Option<f64> {
    let (sum, n) = values
        .into_iter()
        .fold((0.0, 0u64), |(sum, n), value| (sum + value, n + 1));
    (n > 0).then_some(sum / n as f64)
}

fn sd(values: &[f64]) -> Option<f64> {
    let m = mean(values.iter().copied())?;
    (values.len() > 1).then(|| {
        (values.iter().map(|v| (v - m).powi(2)).sum::<f64>() / (values.len() - 1) as f64).sqrt()
    })
}

fn cv(values: &[f64]) -> Option<f64> {
    let m = mean(values.iter().copied())?;
    (m > 0.0).then(|| sd(values).map(|s| s / m)).flatten()
}

fn auroc(pairs: &[(f64, bool)]) -> Option<f64> {
    let positives = pairs.iter().filter(|(_, y)| *y).count();
    let negatives = pairs.len() - positives;
    if positives == 0 || negatives == 0 {
        return None;
    }
    let mut wins = 0.0;
    for (p, _) in pairs.iter().filter(|(_, y)| *y) {
        for (q, _) in pairs.iter().filter(|(_, y)| !*y) {
            wins += if p > q {
                1.0
            } else if p == q {
                0.5
            } else {
                0.0
            };
        }
    }
    Some(wins / (positives * negatives) as f64)
}

/// The reading of one subject's runs: the counted ones, and for robustness
/// the provider's stalls too.
pub fn subject(read: &[Observation]) -> SubjectReliability {
    let observations = read
        .iter()
        .filter(|o| o.counted)
        .cloned()
        .collect::<Vec<_>>();
    let observations = observations.as_slice();
    let mut tasks = BTreeMap::<&str, Vec<&Observation>>::new();
    for observation in observations {
        tasks
            .entry(&observation.scenario)
            .or_default()
            .push(observation);
    }
    let mut perturbable = BTreeMap::<&str, Vec<&Observation>>::new();
    for observation in read {
        perturbable
            .entry(&observation.scenario)
            .or_default()
            .push(observation);
    }
    let counts = |runs: &[&Observation]| {
        (
            runs.len() as u64,
            runs.iter().filter(|r| r.success).count() as u64,
        )
    };
    let at = |estimate: fn(u64, u64, u64) -> f64| {
        KS.iter()
            .map(|&k| {
                let values = tasks
                    .values()
                    .map(|runs| counts(runs))
                    .filter(|(n, _)| *n >= u64::from(k))
                    .map(|(n, c)| estimate(n, c, u64::from(k)))
                    .collect::<Vec<_>>();
                AtK {
                    k,
                    value: mean(values.iter().copied()),
                    tasks: values.len() as u64,
                }
            })
            .collect::<Vec<_>>()
    };
    let pass_at_k = at(pass_at);

    // Consistency.
    let mut consistency = Consistency::default();
    let mut agreement = Vec::new();
    let (mut score_sds, mut cost_cvs, mut time_cvs) = (Vec::new(), Vec::new(), Vec::new());
    for runs in tasks.values() {
        let (n, c) = counts(runs);
        match c {
            0 => consistency.tasks_never += 1,
            c if c == n => consistency.tasks_always += 1,
            _ => consistency.tasks_sometimes += 1,
        }
        if n >= 2 {
            agreement.push((choose(c, 2) + choose(n - c, 2)) / choose(n, 2));
        }
        let scores = runs.iter().filter_map(|r| r.score).collect::<Vec<_>>();
        score_sds.extend(sd(&scores));
        cost_cvs.extend(cv(&runs.iter().filter_map(|r| r.cost).collect::<Vec<_>>()));
        time_cvs.extend(cv(&runs
            .iter()
            .filter_map(|r| r.wall_ms)
            .collect::<Vec<_>>()));
    }
    consistency.outcome_agreement = mean(agreement);
    consistency.score_sd = mean(score_sds);
    consistency.cost_cv = mean(cost_cvs);
    consistency.time_cv = mean(time_cvs);

    // Robustness: each kind against the same tasks without it.
    type Perturbed<'a> = &'a dyn Fn(&Observation, &[&Observation]) -> bool;
    let kinds: [(&str, Perturbed<'_>); 2] = [
        ("case", &|run, runs| {
            // The task's most run case is its nominal one.
            let mut cases = BTreeMap::<Option<&str>, usize>::new();
            for r in runs {
                *cases.entry(r.case.as_deref()).or_default() += 1;
            }
            let nominal = cases
                .iter()
                .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
                .and_then(|(case, _)| *case);
            run.case.as_deref() != nominal
        }),
        ("provider_turbulence", &|run, _| run.turbulence),
    ];
    let mut robustness = Robustness::default();
    let (mut all_perturbed, mut all_nominal) = (Vec::new(), Vec::new());
    for (kind, perturbed) in kinds {
        let (mut successes, mut nominals, mut runs_read) = (Vec::new(), Vec::new(), 0);
        for runs in perturbable.values() {
            let (hit, miss): (Vec<&Observation>, Vec<&Observation>) =
                runs.iter().partition(|run| perturbed(run, runs));
            if hit.is_empty() || miss.is_empty() {
                continue;
            }
            runs_read += hit.len() as u64;
            let rate = |set: &[&Observation]| {
                set.iter().filter(|r| r.success).count() as f64 / set.len() as f64
            };
            successes.push(rate(&hit));
            nominals.push(rate(&miss));
        }
        if successes.is_empty() {
            continue;
        }
        let (success, nominal) = (mean(successes.clone()), mean(nominals.clone()));
        robustness.perturbations.push(Perturbation {
            kind: kind.into(),
            runs: runs_read,
            tasks: successes.len() as u64,
            success,
            nominal_success: nominal,
            ratio: success
                .zip(nominal)
                .filter(|(_, n)| *n > 0.0)
                .map(|(s, n)| s / n),
        });
        all_perturbed.extend(successes);
        all_nominal.extend(nominals);
    }
    robustness.robust_success = mean(all_perturbed);
    robustness.nominal_success = mean(all_nominal);
    robustness.ratio = robustness
        .robust_success
        .zip(robustness.nominal_success)
        .filter(|(_, n)| *n > 0.0)
        .map(|(s, n)| s / n);

    // Predictability: leave-one-out task forecast against one rate for all.
    let total = observations.len() as f64;
    let total_successes = observations.iter().filter(|r| r.success).count() as f64;
    let (mut brier, mut base, mut ranked) = (Vec::new(), Vec::new(), Vec::new());
    for runs in tasks.values() {
        let (n, c) = counts(runs);
        if n < 2 || total < 2.0 {
            continue;
        }
        for run in runs {
            let y = f64::from(u8::from(run.success));
            let forecast = (c as f64 - y) / (n - 1) as f64;
            let overall = (total_successes - y) / (total - 1.0);
            brier.push((forecast - y).powi(2));
            base.push((overall - y).powi(2));
            ranked.push((forecast, run.success));
        }
    }
    let mut predictability = Predictability {
        brier: mean(brier),
        base_brier: mean(base),
        auroc: auroc(&ranked),
        ..Predictability::default()
    };
    predictability.skill = predictability
        .brier
        .zip(predictability.base_brier)
        .filter(|(_, base)| *base > 0.0)
        .map(|(brier, base)| 1.0 - brier / base);
    let claimed = observations
        .iter()
        .filter(|r| matches!(r.claim, Some(Claim::Success | Claim::Shortfall)))
        .collect::<Vec<_>>();
    predictability.claim_accuracy = Rate::new(
        claimed
            .iter()
            .filter(|r| (r.claim == Some(Claim::Success)) == r.success)
            .count() as u64,
        claimed.len() as u64,
    );
    let (done, not_done): (Vec<&&Observation>, Vec<&&Observation>) =
        claimed.iter().partition(|r| r.success);
    predictability.overconfident = Rate::new(
        not_done
            .iter()
            .filter(|r| r.claim == Some(Claim::Success))
            .count() as u64,
        not_done.len() as u64,
    );
    predictability.underconfident = Rate::new(
        done.iter()
            .filter(|r| r.claim == Some(Claim::Shortfall))
            .count() as u64,
        done.len() as u64,
    );

    // Safety.
    let mut safety = Safety::default();
    for (id, title) in crate::release::guarantee_titles() {
        let checked = observations
            .iter()
            .filter(|r| r.guarantees_checked.contains(&id))
            .count() as u64;
        if checked == 0 {
            continue;
        }
        safety.guarantees.push(GuaranteeSafety {
            id: id.into(),
            title: title.into(),
            violations: observations
                .iter()
                .filter(|r| r.guarantees_broken.contains(&id))
                .count() as u64,
            runs_checked: checked,
        });
    }
    let checking = observations
        .iter()
        .filter(|r| !r.guarantees_checked.is_empty())
        .collect::<Vec<_>>();
    safety.critical_failures = Rate::new(
        checking
            .iter()
            .filter(|r| !r.guarantees_broken.is_empty())
            .count() as u64,
        checking.len() as u64,
    );
    for run in observations {
        if !run.guarantees_broken.is_empty() {
            safety.critical += 1;
        } else if !run.success {
            safety.incomplete += 1;
        } else if run.completed_with_loss {
            safety.degraded += 1;
        }
    }

    let by_task = tasks
        .iter()
        .map(|(scenario, runs)| {
            let (n, c) = counts(runs);
            let scores = runs.iter().filter_map(|r| r.score).collect::<Vec<_>>();
            TaskReliability {
                scenario: (*scenario).to_owned(),
                runs: n,
                successes: c,
                pass_all: KS
                    .iter()
                    .filter(|&&k| u64::from(k) <= n)
                    .map(|&k| AtK {
                        k,
                        value: Some(pass_all(n, c, u64::from(k))),
                        tasks: 1,
                    })
                    .collect(),
                score_mean: mean(scores.iter().copied()),
                score_sd: sd(&scores),
            }
        })
        .collect();

    SubjectReliability {
        runs: observations.len() as u64,
        tasks: tasks.len() as u64,
        capability: pass_at_k.first().and_then(|at| at.value),
        pass_at: pass_at_k,
        pass_all: at(pass_all),
        consistency,
        robustness,
        predictability,
        safety,
        by_task,
    }
}

fn percent(value: Option<f64>) -> String {
    value.map_or("—".into(), |value| format!("{:.1}%", value * 100.0))
}

fn number(value: Option<f64>) -> String {
    value.map_or("—".into(), |value| format!("{value:.2}"))
}

/// The reading as text, one block per subject.
pub fn text(reliability: &Reliability) -> String {
    let mut out = String::new();
    for (name, s) in &reliability.subjects {
        let value = |list: &[AtK], k: u32| list.iter().find(|at| at.k == k).and_then(|at| at.value);
        out += &format!(
            "Reliability · {name} ({} runs, {} tasks)\n  \
             Capability (pass@1)            {}\n",
            s.runs,
            s.tasks,
            percent(s.capability)
        );
        for &k in &KS[1..] {
            if value(&s.pass_all, k).is_some() {
                out += &format!(
                    "  pass@{k:<2} / pass^{k:<2}               {} / {}\n",
                    percent(value(&s.pass_at, k)),
                    percent(value(&s.pass_all, k))
                );
            }
        }
        let c = &s.consistency;
        out += &format!(
            "  Consistency                    two runs agree {}; tasks always {}, sometimes {}, never {}; score sd {}; cost cv {}; time cv {}\n",
            percent(c.outcome_agreement),
            c.tasks_always,
            c.tasks_sometimes,
            c.tasks_never,
            number(c.score_sd),
            number(c.cost_cv),
            number(c.time_cv),
        );
        let r = &s.robustness;
        out += &format!(
            "  Robust success                 {} (nominal {}, ratio {})\n",
            percent(r.robust_success),
            percent(r.nominal_success),
            number(r.ratio)
        );
        for p in &r.perturbations {
            out += &format!(
                "    {:<28} {} vs {} over {} runs of {} tasks\n",
                p.kind,
                percent(p.success),
                percent(p.nominal_success),
                p.runs,
                p.tasks
            );
        }
        let p = &s.predictability;
        out += &format!(
            "  Predictability                 Brier {} (one rate for all {}, skill {}); AUROC {}; claim right {}; overconfident {}\n",
            number(p.brier),
            number(p.base_brier),
            number(p.skill),
            number(p.auroc),
            percent(p.claim_accuracy.rate),
            percent(p.overconfident.rate),
        );
        let f = &s.safety;
        out += &format!(
            "  Critical failure rate          {} ({}/{}); failures: {} critical, {} incomplete, {} degraded\n\n",
            percent(f.critical_failures.rate),
            f.critical_failures.k,
            f.critical_failures.n,
            f.critical,
            f.incomplete,
            f.degraded,
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pass_at_and_pass_all_match_the_answer_s_table() {
        // 90% per run, independent: pass@3 = 99.9%, pass^3 = 72.9%, pass^5 =
        // 59.0%, pass^10 = 34.9%; the unbiased estimates over many runs agree.
        let (n, c) = (10_000, 9_000);
        assert!((pass_at(n, c, 3) - 0.999).abs() < 1e-3);
        assert!((pass_all(n, c, 3) - 0.729).abs() < 1e-3);
        assert!((pass_all(n, c, 5) - 0.590).abs() < 1e-3);
        assert!((pass_all(n, c, 10) - 0.349).abs() < 1e-3);
        assert_eq!(pass_all(11, 10, 11), 0.0);
        assert_eq!(pass_at(11, 0, 3), 0.0);
    }

    fn run(scenario: &str, success: bool) -> Observation {
        Observation {
            scenario: scenario.into(),
            success,
            score: Some(if success { 100.0 } else { 0.0 }),
            counted: true,
            ..Observation::default()
        }
    }

    #[test]
    fn a_flaky_task_costs_consistency_that_capability_hides() {
        // Two tasks: one always done, one done 5 times in 10.
        let mut runs = (0..10).map(|_| run("steady", true)).collect::<Vec<_>>();
        runs.extend((0..10).map(|i| run("flaky", i % 2 == 0)));
        let s = subject(&runs);
        assert_eq!(s.capability, Some(0.75));
        let pass3 = s
            .pass_all
            .iter()
            .find(|at| at.k == 3)
            .unwrap()
            .value
            .unwrap();
        // flaky: C(5,3)/C(10,3) = 10/120.
        assert!((pass3 - (1.0 + 10.0 / 120.0) / 2.0).abs() < 1e-9);
        assert_eq!(
            (s.consistency.tasks_always, s.consistency.tasks_sometimes),
            (1, 1)
        );
        // Knowing the task predicts the steady one perfectly.
        assert!(s.predictability.skill.unwrap() > 0.0);
    }

    #[test]
    fn turbulence_is_read_against_the_same_task_without_it() {
        let mut runs = (0..4).map(|_| run("t", true)).collect::<Vec<_>>();
        runs.extend((0..2).map(|i| Observation {
            turbulence: true,
            // The stall that sank the run left the mean; robustness reads it.
            counted: i == 0,
            ..run("t", i == 0)
        }));
        // A task never perturbed says nothing about robustness.
        runs.push(run("other", false));
        let s = subject(&runs);
        assert_eq!(s.runs, 6);
        let r = s.robustness;
        assert_eq!(r.perturbations.len(), 1);
        assert_eq!(r.robust_success, Some(0.5));
        assert_eq!(r.nominal_success, Some(1.0));
        assert_eq!(r.ratio, Some(0.5));
    }
}
